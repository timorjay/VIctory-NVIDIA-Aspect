//! Host descriptor heaps behind the title's shader-visible heaps (decision
//! 0007, step 3). Translated shaders index the heaps directly at the
//! title's descriptor positions, so each host heap keeps the title heap's
//! order: slot `i` is made from what the title wrote at slot `i`, when it
//! writes it (view creation and descriptor copies) and again when a draw
//! reads it through a table and finds the slot changed.

use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{VIEW_TAG, View, view_at};
use crate::host::host;

mod by_resource;
pub(crate) mod cbv;
pub(crate) mod copies;
pub(crate) mod far;
mod hint;
mod keep;
pub(crate) mod read_once;
mod shared;
mod stamped;

/// A set of a heap's slots, a bit for each: no lock (a pass that went through
/// a set of 70,000 under its lock kept everyone who writes slots waiting for
/// 5 ms of a frame, timeline thin-6).
struct Slots(Vec<std::sync::atomic::AtomicU64>);

impl Slots {
    fn new(count: usize) -> Self {
        let mut bits = Vec::new();
        bits.resize_with(count.div_ceil(64), Default::default);
        Slots(bits)
    }

    fn put(&self, slot: u32) {
        if let Some(bits) = self.0.get(slot as usize / 64) {
            bits.fetch_or(1 << (slot % 64), std::sync::atomic::Ordering::AcqRel);
        }
    }

    /// Whether it was there.
    fn remove(&self, slot: u32) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let bit = 1 << (slot % 64);
        self.0.get(slot as usize / 64).is_some_and(|bits| {
            bits.load(Acquire) & bit != 0 && bits.fetch_and(!bit, AcqRel) & bit != 0
        })
    }

    fn of(n: usize, mut bits: u64, out: &mut Vec<u32>, which: &impl Fn(u32) -> bool) {
        while bits != 0 {
            let slot = n as u32 * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            if which(slot) {
                out.push(slot);
            }
        }
    }

    /// Those that `which` says, in order.
    fn all(&self, which: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            Self::of(n, bits.load(std::sync::atomic::Ordering::Acquire), &mut out, &which);
        }
        out
    }

    /// All of them, and none is left.
    fn take(&self) -> Vec<u32> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            if bits.load(Acquire) != 0 {
                Self::of(n, bits.swap(0, AcqRel), &mut out, &|_| true);
            }
        }
        out
    }
}

/// The record each slot of a heap was last made from, and a lock for every
/// few hundredth of the slots: whoever makes a slot holds its lock, and no
/// other.
///
/// One lock for the heap was what everything of a frame waited for once the
/// lists were translated by threads of ours: half of what those did, two
/// thirds of the heaps' records and half of the pass over the buffer views
/// (profile thin-2).
struct Made {
    keys: Vec<std::sync::atomic::AtomicU64>,
    /// [`Made::LOCKS`] of them, or [`Made::SPREAD_LOCKS`] with
    /// [`lock_spread`] (the same for every heap of a run).
    locks: Box<[Mutex<()>]>,
}

impl Made {
    const LOCKS: usize = 512;
    const SPREAD_LOCKS: usize = 4096;

    fn new(count: usize) -> Self {
        let mut keys = Vec::new();
        keys.resize_with(count, Default::default);
        let locks = if lock_spread() { Self::SPREAD_LOCKS } else { Self::LOCKS };
        Made { keys, locks: (0..locks).map(|_| Mutex::new(())).collect() }
    }

    /// The lock slot `index` is made under. Neighbours have different ones.
    fn lock(&self, index: u32) -> std::sync::MutexGuard<'_, ()> {
        self.locks[lock_at(index, self.locks.len())].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, index: u32) -> Option<u64> {
        Some(self.keys.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Under the slot's lock.
    fn set(&self, index: u32, key: u64) {
        if let Some(k) = self.keys.get(index as usize) {
            k.store(key, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Whether [`Made`] has 4,096 locks picked by a multiplicative hash of the
/// slot instead of 512 picked by `index % 512` (`VICTORY_LOCK_SPREAD=1`;
/// off by default; read once, as it sizes every heap's locks: the two ways
/// must not meet in one run).
///
/// Ported from ImTaneax/VIctory-RTX3050-4gb 6c93913d (on by default there).
/// By `index % 512` jobs that walk contiguous runs of slots side by side
/// meet on the same lock whenever they lie a multiple of 512 apart (jobs of
/// 1,024 slots always do). Measured there (bench/nightlog.md, 30.11. 15:05,
/// same route): waiting for slots' locks 40.3 ms a frame for 10,134 slots
/// mirrored outside draws before, 14.0 ms for 10,438 after (-65 %); frame
/// rate within noise. No slot's lock is taken while another's is held, so
/// two slots that now share a lock cannot wait on each other.
fn lock_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LOCK_SPREAD").is_some_and(|v| v != "0"))
}

/// Which of `locks` locks slot `index` is made under: `index % 512` with
/// [`Made::LOCKS`] of them, else the top 12 bits of a Fibonacci hash.
fn lock_at(index: u32, locks: usize) -> usize {
    if locks == Made::LOCKS {
        index as usize % Made::LOCKS
    } else {
        (index.wrapping_mul(0x9E37_79B1) >> 20) as usize % locks
    }
}

#[cfg(test)]
mod lock_spread_tests {
    use super::{Made, lock_at};

    /// Off, the lock is the slot's number modulo 512, as it always was.
    #[test]
    fn unspread_locks_are_the_slot_modulo_512() {
        for index in [0, 1, 511, 512, 513, 70_000, u32::MAX] {
            assert_eq!(lock_at(index, Made::LOCKS), index as usize % 512);
        }
    }

    /// Spread, every lock is one of the 4,096, neighbours differ, and so do
    /// slots 512 or 1,024 apart (which met on one lock before).
    #[test]
    fn spread_locks_part_neighbours_and_slots_512_apart() {
        for index in 0..200_000u32 {
            let at = lock_at(index, Made::SPREAD_LOCKS);
            assert!(at < Made::SPREAD_LOCKS);
            for apart in [1, 512, 1024] {
                assert_ne!(at, lock_at(index + apart, Made::SPREAD_LOCKS), "{index} and {apart} on");
            }
        }
    }
}

pub(crate) struct HostHeap {
    pub(crate) heap: ID3D12DescriptorHeap,
    /// The host copy and range each slot's buffer view reads, and the passes
    /// made over them (`crate::draw`'s `heap_buffer_pass`). They were kept in
    /// one table of every heap by its address, never taken out: a heap let
    /// go kept the host copies its views had read alive for the run, and a
    /// heap made later at the same address took its ranges as its own.
    /// (With the spans of the copies kept beside them,
    /// `VICTORY_INDEX_HEAP_SPANS`: `crate::draw::HeapSweep`.)
    pub(crate) buffer_ranges: Mutex<(u64, crate::draw::HeapSweep<crate::shadow::Shadow>)>,
    cpu: usize,
    step: u32,
    /// Slots mirroring the title's; view heaps have `dynamic` more.
    count: u32,
    /// Dynamic slots past `count`: [`DYNAMIC`] in view heaps, none in
    /// sampler heaps. (Upstream falls back to 2^16 on a capped host heap;
    /// ours keeps 2^18 there: 2^16 and 2^17 both ran out in this title.)
    dynamic: u32,
    sampler: bool,
    /// Where the raw twins of the title's slots start
    /// (`victory_shader::emit::raw_views`; 0: there are none), and which of
    /// them are not null.
    raw: u32,
    twins: Vec<std::sync::atomic::AtomicBool>,
    /// When each slot was written last (with `crate::book`; else empty).
    #[cfg(feature = "diagnostics")]
    written: Vec<std::sync::atomic::AtomicU32>,
    /// The record (view index and generation) each slot was last made from.
    made: Made,
    /// The same for a slot whose descriptor is made and stays (else 0): what
    /// [`HostHeap::mirror`] asks first, without the lock. Changed under it.
    quick: Vec<std::sync::atomic::AtomicU64>,
    /// The records of the title's heap as the pass over records copied in
    /// as bytes last saw them ([`Copied::changes`]). Made on first
    /// use.
    copied: Mutex<Vec<u8>>,
    /// New ones of them that wait for a draw ([`HostHeap::copied_wait`]),
    /// by the frame they were found in.
    waiting: Mutex<std::collections::VecDeque<(u64, Vec<u32>)>>,
    /// The slots made from a texture whose memory was found away, with what
    /// they were made from and when that was
    /// ([`HostHeap::texture_slot_gone`]).
    away: Mutex<std::collections::HashMap<u32, (u64, u64)>>,
    /// The host resource each slot views, held while the slot does: shaders
    /// index heaps directly, so a slot the title has not rewritten since it
    /// released the resource may still be read, and a freed host resource
    /// read there is a GPU page fault (the console reads stale memory).
    ///
    /// A lock for each slot: one for the heap was what the recording threads
    /// waited for most (5.6 % of their time, profile waits-1: each descriptor
    /// made for a draw takes it, and lets go of what the slot held under it).
    kept: Box<[Mutex<Option<SlotResource>>]>,
    /// Where the search for free dynamic slots starts, and which are taken
    /// (by lists not yet reset).
    next: Mutex<(u32, Taken)>,
    /// How many dynamic slots are free (changed under `next`'s lock): with
    /// fewer than a table needs, the search is not made. Once the world
    /// had taken them all, every later table of the frame searched every
    /// slot before it was refused.
    free: std::sync::atomic::AtomicU32,
    /// The shortest table that found no run of free slots since slots were
    /// last given back (changed under `next`'s lock; `u32::MAX`: none).
    /// Until something is given back the free runs only shrink, so a table
    /// of that length or longer is refused without the search. Enough
    /// slots were free, but in pieces, and every such table walked the
    /// whole ring before it was refused: 0.33 ms each with 131,072 slots,
    /// 1.0 s of the recording threads in a frame that refused 3,143 (run
    /// 45), under the lock all of them need. (A free run that lies across
    /// the place the search starts from is seen by neither.)
    too_long: std::sync::atomic::AtomicU32,
    /// The blocks of dynamic slots the recording threads hand their tables
    /// out of ([`dyn_blocks`]), one a thread by its turn
    /// ([`crate::striped::slot`]; view heaps only): the slots of each still
    /// to hand out, `[first, end)` among the dynamic ones. They are taken in
    /// `next`'s set while a block holds them.
    blocks: Box<[Mutex<(u32, u32)>]>,
    /// How many slots the blocks hold all together (changed under a block's
    /// lock): at most [`BLOCK_STRIPES`] blocks of [`BLOCK`].
    idle: std::sync::atomic::AtomicU32,
    /// View heaps: the bytes per element of the buffer view at each title
    /// slot, for shaders that pick a buffer by an index they compute
    /// (`victory_shader::emit::SLOT_STRIDES`): an upload buffer of
    /// `SLOT_STRIDES_COUNT` dwords, its GPU address and its mapping.
    strides: Option<(ID3D12Resource, u64, usize)>,
    /// Title slots holding buffer views. Such a view gets its host slot
    /// (and its memory a host copy) only when something reads it: a draw
    /// through a table, or [`HostHeap::buffer_slots`] for shaders that pick
    /// buffers from the whole heap.
    buffers: Slots,
    /// Of those and of the slots that left the set: the ones written since
    /// [`HostHeap::buffer_changes`] last took them.
    changed: Slots,
    /// Title slots holding a view of a texture the title may fill itself (a
    /// placed texture, a texture object), with the frame from which they
    /// are due: such a texture is uploaded when a draw reads it through a
    /// table; one a shader picks by a computed index is brought up to date
    /// from here ([`HostHeap::texture_slots_due`]).
    textures: Mutex<TextureQueue>,
    /// What `textures` holds, read without its lock ([`QueueMarks`]).
    marks: std::sync::Arc<QueueMarks>,
    /// Per title slot, the frame (plus one; 0: never) in which a draw last
    /// read it through a table, or made a table it lies in (with
    /// [`TABLED_READ`] set if the draw read it). The draw that
    /// reads such a slot brings its texture up to date itself and the slot
    /// then leaves `textures`; a write of a slot that was a table's within
    /// the last [`TABLED_FRAMES`] frames is due only [`TABLED_GRACE`]
    /// frames later, by when its draw has read it. A title that builds a
    /// table per draw writes thousands of texture views a frame into slots
    /// only tables read (the title: some 2,500 a frame in its
    /// opening cutscene, a few hundred textures over and over), and every
    /// one of them stood in the queue of textures picked by index, ahead
    /// of or behind the ones shaders do pick by index.
    tabled: Vec<std::sync::atomic::AtomicU32>,
    /// The title memory each placed texture view of this heap describes,
    /// by slot and by address ([`Spans`]): which slots a newer view of
    /// other memory there makes stale, and which to look at again when the
    /// runtime maps, unmaps or writes memory ([`remapped`]).
    placed: std::sync::Arc<Mutex<Spans>>,
    /// The slots that may be in `placed` (a slot noted there is put here
    /// under its lock, and taken out when it is forgotten there; a slot
    /// another's view made stale stays, which says only "may"): a write of
    /// any other view needs nothing of `placed` ([`spans_quick`]).
    spanned: Slots,
    /// Tables reaching past the host heap's end kept across lists and frames
    /// (`VICTORY_FAR_TABLES`), in dynamic slots taken for them at the first
    /// one ([`far`]).
    far: far::Place,
}

/// Since the last frame line: writes that left `placed` alone
/// ([`spans_quick`]), writes that took its lock.
pub(crate) static SPANS_QUICK: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a slot's write of no placed texture view leaves `placed` alone
/// when the slot is not in it ([`HostHeap::spanned`]; `VICTORY_SPANS_QUICK=1`;
/// off by default: its lock is taken for every write, as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD a284ca7 (on by default there).
/// Every record the pass over records copied as bytes mirrors went by that
/// one lock of the heap, from six threads, with the title's own threads and
/// the texture passes: 4 of the 16 ms a frame the submitting thread waited
/// for that pass were its threads waiting there (their run city4, timeline
/// 113). What is done is the same: forgetting a slot that is not there does
/// nothing.
fn spans_quick() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SPANS_QUICK") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SPANS_QUICK").is_some_and(|v| v != "0"))
}

/// The spans of every view heap made ([`HostHeap::placed`]), for the
/// texture code, which has no heap at hand ([`next_start`],
/// [`first_viewed`]).
static PLACED_SPANS: Mutex<Vec<std::sync::Weak<Mutex<Spans>>>> = Mutex::new(Vec::new());

/// Where the next texture placed inside `[start, end)` starts, past the
/// first bytes of the one at `start` ([`HEAD`]): what is there of the
/// texture at `start` ends there, whatever its full size. `None`: no view
/// in a slot shaders pick by index describes memory in that range.
pub(crate) fn next_start(start: u64, end: u64) -> Option<u64> {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter_map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).next_start(start, end))
        .min()
}

/// The lowest level that a view of the placed texture at `start` shows,
/// over the slots shaders pick by index that hold one now. The title
/// views a texture from the first level it holds. `None`: no such slot.
pub(crate) fn first_viewed(start: u64) -> Option<u32> {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter_map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).first_viewed(start))
        .min()
}

/// Levels on demand (`crate::tiles`): where the placed textures start
/// whose first level with memory changed since a texture pass last took
/// them ([`HostHeap::texture_views_remade`]).
static RESHOWN: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// The first level with memory of the placed texture at `start` changed:
/// its slots are made again at the next texture pass.
pub(crate) fn levels_changed(start: u64) {
    RESHOWN.lock().unwrap_or_else(|e| e.into_inner()).push(start);
}

/// [`levels_changed`] once the submissions begun so far (that of the list
/// whose step calls this among them) have run.
pub(crate) fn levels_changed_after(start: u64) {
    reshow_after(start, None);
}

/// With `VICTORY_SHOW_MAPPED` (`crate::resource::show_mapped`): an upload of
/// the placed texture at `start` found its levels from `mip` on mapped.
/// Once the submissions begun so far have run, its views start there
/// (`holds.visible_mip`), and its slots are made again ([`levels_changed`]).
/// From nightmarecatt/VIctory-NVIDIA 4a029b0b.
pub(crate) fn mapped_mip_uploaded(start: u64, holds: std::sync::Arc<crate::resource::Holds>, mip: u32) {
    reshow_after(start, Some((holds, mip)));
}

fn reshow_after(start: u64, mapped_mip: Option<(std::sync::Arc<crate::resource::Holds>, u32)>) {
    let after = crate::host::submissions().0;
    RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner()).push(Reshow { after, start, mapped_mip });
}

/// A change of the levels a placed texture's views show, due once
/// submission `after` has run ([`levels_changed_after`],
/// [`mapped_mip_uploaded`]).
struct Reshow {
    after: u64,
    start: u64,
    mapped_mip: Option<(std::sync::Arc<crate::resource::Holds>, u32)>,
}

static RESHOWN_AFTER: Mutex<Vec<Reshow>> = Mutex::new(Vec::new());

/// Slots that show a placed texture from another level than the title's view
/// in them says now, and are made from that view when the upload it needs
/// has run ([`HostHeap::texture_slot_flip`]).
struct Flip {
    /// The submission to wait for.
    after: u64,
    /// The heap (its address), the slot, where its record is and which
    /// record it was.
    heap: usize,
    index: u32,
    handle: u64,
    key: u64,
    /// The frame it was asked in, of a slot that shows nothing of the
    /// texture until then ([`HostHeap::texture_slot_show_after`]).
    late: Option<u64>,
}

/// Whether a title slot shows a texture that is new to it only once the
/// submission with its upload has finished (`VICTORY_SHOW_AFTER=1`; off).
/// Shown at once, the lists already on the card read it by index while it is
/// made: all three losses whose report had the address book (n08, n11, n15)
/// were page faults in a texture made and shown in the last tenth of a
/// second.
pub(crate) fn show_after() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHOW_AFTER").is_some_and(|v| v != "0"))
}

/// Slots shown late ([`show_after`]), the frames they waited, the longest;
/// those that were given the neutral texture meanwhile; those not shown any
/// more when their time came.
static LATE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What a texture slot showed before its last write: its record (0: null or
/// the neutral texture), when (ms), and the submissions begun and finished.
#[cfg(feature = "diagnostics")]
static BEFORE: Mutex<std::collections::BTreeMap<u32, (u64, u64, (u64, u64), &'static str)>> =
    Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
fn note_before(index: u32, was: u64, by: &'static str) {
    if crate::book::on() {
        let entry = (was, crate::host::now_ms(), crate::host::submissions(), by);
        BEFORE.lock().unwrap_or_else(|e| e.into_inner()).insert(index, entry);
    }
}

/// A 1x1 gray texture, in the place of one that is not there yet.
fn neutral() -> Option<&'static ID3D12Resource> {
    static TEXTURE: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
    TEXTURE
        .get_or_init(|| {
            let host = host()?;
            let device = &host.device;
            let (from, data) = host.upload_buffer(256)?;
            // SAFETY: the buffer's mapping; plain creation and recording,
            // waited for before what it names goes.
            unsafe {
                std::ptr::write_bytes(data, 0x80, 256);
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: 1,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                    .ok()?;
                let made = made?;
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })
                    .ok()?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).ok()?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).ok()?;
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&made),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 1,
                        Height: 1,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&from),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
                list.Close().ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).ok()?)]);
                queue.Signal(&fence, 1).ok()?;
                // (Without an event: this waits.)
                fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).ok()?;
                Some(made)
            }
        })
        .as_ref()
}

/// Makes the descriptor of [`neutral`] for a slot of `view` at `at`, if the
/// view is a 2D texture's or an array's; else a null one of its kind.
fn neutral_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    const TEXTURE2D: u32 = 4;
    const TEXTURE2D_ARRAY: u32 = 5;
    let dimension = match view {
        View::Shader(_, Some(desc)) => desc[1],
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        _ => 0,
    };
    let desc = match dimension {
        TEXTURE2D => D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        },
        TEXTURE2D_ARRAY => D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
            },
        },
        _ => {
            null_for(view, at);
            return None;
        }
    };
    let (Some(texture), Some(host)) = (neutral(), host()) else {
        null_for(view, at);
        return None;
    };
    // SAFETY: a slot of our heap, a live texture.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    Some(texture.clone())
}

static FLIPS: Mutex<Vec<Flip>> = Mutex::new(Vec::new());

/// A slot that goes on showing another texture of the same description
/// until its new one is made and uploaded (as the title wrote it,
/// [`HostHeap::mirror`], or as the texture pass took it,
/// [`HostHeap::show_later`]): the title record's handle and key, the frame
/// it was first so, and why the swap that was to end it was let go, if one
/// was.
struct Holding {
    handle: u64,
    key: u64,
    since: u64,
    why: &'static str,
}

/// The slots kept so, by heap (its address) and slot. A swap is made only
/// by a flip ([`HostHeap::texture_slots_flip`]), and a flip is let go when
/// the record was written again, when the texture's memory was unmapped by
/// then, when the host could not make the view, or never comes (a list
/// whose steps never ran, an upload job that did not end). The write
/// was marked done when the upload was recorded: nothing brought the slot
/// back to the queue, and it showed the other texture for the rest of the
/// run. (And while the card has no room, the pass holds back the slot of a
/// texture without its host copy, which goes on showing the other one as
/// long as that lasts.) The prison guard's forearms showed a normal map's flat blue in
/// some runs and the tattooed skin in others (amb-t6, amb-t8).
static HOLDING: Mutex<std::collections::BTreeMap<(usize, u32), Holding>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Since the start: slots found still showing the texture they showed
/// before their new one [`kept_sweep`] frames after it was asked for (a
/// lost swap); of them made from their new view; whose new texture had no
/// host copy yet (due again, left as they were: the card may have had no
/// room); given the neutral texture (the host could not make the view);
/// and flips let go because the host could not make the view (index 3).
static SWEPT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// After how many frames a slot that still shows the texture it showed
/// before its new one, with the title's record unchanged, is taken for a
/// lost swap: it is made from its new view then if that texture has its
/// host copy (the neutral texture if the host cannot make the view), and
/// its texture is due again either way (`VICTORY_KEPT_SWEEP=<frames>`, 120; `0`: such slots are counted and
/// logged and stay as they are, as before).
fn kept_sweep() -> (u64, bool) {
    const FRAMES: u64 = 120;
    static SWEEP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let frames = *SWEEP.get_or_init(|| {
        std::env::var("VICTORY_KEPT_SWEEP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(FRAMES)
    });
    if frames == 0 { (FRAMES, false) } else { (frames, true) }
}

/// Why the flip of a kept slot was let go: noted on its [`Holding`].
fn holding_lost(heap: usize, index: u32, key: u64, why: &'static str) {
    let mut holding = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = holding.get_mut(&(heap, index))
        && h.key == key
    {
        h.why = why;
    }
}

/// Slots that waited for an upload ahead of the lists
/// (`crate::texture::ahead`) that failed or found nothing to upload
/// (`VICTORY_AHEAD_REQUEUE`): `(heap, slot, handle, record key)`, made due
/// again by the next texture pass ([`HostHeap::texture_slots_remapped`]),
/// where they showed the neutral texture until another write or look
/// brought them back (from crossducking/RAZDA4A-XEN 75333d7b).
static AHEAD_REQUEUE: Mutex<Vec<(usize, u32, u64, u64)>> = Mutex::new(Vec::new());

/// Makes the slots whose new texture's upload has run
/// ([`HostHeap::texture_slots_flip`]); on any thread. Not if the heap is at
/// something else: the next texture pass does.
pub(crate) fn flip_now() {
    let _ = super::with_view_heap(HostHeap::texture_slots_flip);
}

/// Since the start: slots made from their new view after its upload had run,
/// and those the title had written again by then.
pub(crate) static FLIPPED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The key of the record at `handle`, a view's descriptor slot; 0: none.
fn record_key(handle: u64) -> u64 {
    // SAFETY: the handle is a descriptor slot in title memory.
    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 }
}

/// Levels on demand (`crate::tiles`): where the placed textures start
/// whose last upload left a held level without tiles (the card had no
/// room, or no heap could be had), and when (`crate::host::moment`). A
/// texture pass makes their slots due again once the card has room
/// ([`HostHeap::texture_slots_waiting`]).
static WAITING: Mutex<std::collections::BTreeMap<u64, u64>> = Mutex::new(std::collections::BTreeMap::new());

/// The last upload of the placed texture at `start` left a held level
/// without tiles. A texture picked by index is uploaded once and then
/// only when its memory is found changed, and its staging buffer goes
/// with the upload: without this the level stayed empty (the texture
/// blurred, or black if no level had tiles) for as long as the title left
/// its memory alone, where a texture refused for want of room is tried
/// again.
pub(crate) fn levels_waiting(start: u64) {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).insert(start, crate::host::moment());
}

/// Placed textures (by the start of their memory) filled while the runtime
/// was remapping with less than was mapped of them
/// (`crate::texture::fill_unlocked`), whose slots the next texture pass
/// makes due again; and how often in a row that was, which ends it: memory
/// that is shown and cannot be read would be uploaded again every frame.
static SHORT: Mutex<(std::collections::BTreeSet<u64>, std::collections::BTreeMap<u64, u32>)> =
    Mutex::new((std::collections::BTreeSet::new(), std::collections::BTreeMap::new()));

/// Fillings in a row of one texture that got less than was mapped, after
/// which its slots wait for the next notice of its memory.
const SHORT_IN_A_ROW: u32 = 8;

/// The placed texture at `start` was filled with less than was mapped.
pub(crate) fn read_short(start: u64) {
    let mut short = SHORT.lock().unwrap_or_else(|e| e.into_inner());
    let times = short.1.entry(start).or_insert(0);
    *times += 1;
    if *times <= SHORT_IN_A_ROW {
        short.0.insert(start);
    }
}

/// The placed texture at `start` was filled with all that was mapped.
pub(crate) fn read_all(start: u64) {
    let mut short = SHORT.lock().unwrap_or_else(|e| e.into_inner());
    if !short.1.is_empty() {
        short.1.remove(&start);
    }
}

/// Title memory by the placed texture views that describe it: per span of
/// memory (its start, its end at full size) the title slots holding a
/// view of a texture that takes exactly that span. A console title need
/// not clear a descriptor when it streams a texture out, so a newer view
/// that cannot be there together with an older one is all that says the
/// older one is stale ([`Rule`] says when that is). Views of one span with
/// different descriptions (the formats of one family, say) are one
/// texture's.
///
/// Spans may overlap: a texture's smallest levels lie at the start of its
/// memory, and a title that holds only those puts the next texture where
/// the larger ones would be (the title: three 512x256 textures
/// of 0x2c000 bytes each whose starts are 0x2000 and 0x4000 apart, all
/// three read by the same frame's draws, run 188). What is there of a
/// texture ends where the next one starts.
/// No host heap is needed, so it is tested without one.
#[derive(Default)]
pub(crate) struct Spans {
    /// When a newer view makes an older one stale.
    rule: Rule,
    by_start: std::collections::BTreeMap<u64, (u64, std::collections::BTreeSet<u32>)>,
    by_slot: std::collections::HashMap<u32, u64>,
    /// The level each slot's view starts at, and where what it is read from
    /// ends ([`Spans::shows`]).
    first: std::collections::HashMap<u32, (u32, u64)>,
    /// The bytes a placed texture takes, by resource description: worked
    /// out once for each (a title writes the views of a few thousand
    /// descriptions, thousands of times a frame). By description without
    /// its filler words (`crate::resource::without_filler`), which do not
    /// change the size: with them the map took a key for nearly every view
    /// written, for the run.
    sizes: std::collections::HashMap<[u32; 14], Option<u64>>,
}

/// When a view the title writes makes an older view of other memory stale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Rule {
    /// When it starts where the older one starts: at the same address
    /// with another length, or within the older one's first [`HEAD`]
    /// bytes (or the older within its own). No two textures share the
    /// block of their smallest levels. A view that only reaches into the
    /// address range of an older texture's larger levels says nothing.
    /// With [`stale_by_footprint`] (on) the head is bounded by each one's
    /// full footprint: two views that share no byte never clash.
    #[default]
    Start,
    /// Whenever their spans at full size overlap (the rule until run
    /// 188, where it made null the slots of textures packed as above:
    /// each view written took its neighbours out of the queue and off the
    /// card, for good). `VICTORY_STALE_TEXTURES=overlap`.
    Overlap,
    /// Never; a view that would be stale under [`Rule::Overlap`] is left
    /// out of the spans instead. `VICTORY_STALE_TEXTURES=0`, as before.
    Never,
}

/// The first bytes of a placed texture that are its own under
/// [`Rule::Start`]: the 4 KiB block its smallest levels share. (Of 129
/// pairs of overlapping neighbours in the listings of runs 188 and 189,
/// none starts closer than 0x2000 to the one before it.)
const HEAD: u64 = 4096;

/// Whether [`Rule::Start`]'s head is bounded by the texture's full
/// footprint (`VICTORY_STALE_FOOTPRINT=0`: the plain 4 KiB distance, as
/// before). Small linear textures are shorter than the head, and the title
/// packs several of them under one block or into one 4 KiB page: each one
/// written took its neighbours, which share no byte with it, for older
/// views of the same memory and made their slots stale. Bounded, a view
/// clashes only with an older one that it overlaps and that starts within
/// its head, or into whose head it starts. Views that overlap are judged
/// as before. Ported from nightmarecatt/VIctory-NVIDIA e308469a (a fork of
/// trustno1-coder/VIctory-NVIDIA).
fn stale_by_footprint() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STALE_FOOTPRINT").is_none_or(|v| v != "0"))
}

/// Under [`Rule::Start`], the starts of `by_start` (start to end, slots)
/// a view of `[start, end)` clashes with: those within [`HEAD`] of its
/// start; with `footprint` ([`stale_by_footprint`]) only those that begin
/// before its end and end after its start.
fn head_clashes(
    by_start: &std::collections::BTreeMap<u64, (u64, std::collections::BTreeSet<u32>)>,
    start: u64,
    end: u64,
    footprint: bool,
) -> Vec<u64> {
    let from = start.saturating_sub(HEAD - 1);
    if !footprint {
        return by_start.range(from..start.saturating_add(HEAD)).map(|(at, _)| *at).collect();
    }
    let until = end.min(start.saturating_add(HEAD));
    if until <= from {
        return Vec::new();
    }
    by_start.range(from..until).filter_map(|(&at, &(old_end, _))| (old_end > start).then_some(at)).collect()
}

impl Spans {
    /// The bytes of title memory a placed texture with the resource
    /// description `desc` takes (`crate::resource::placed_bytes`).
    fn bytes(&mut self, desc: &[u32; 14]) -> Option<u64> {
        let desc = crate::resource::without_filler(desc);
        *self.sizes.entry(desc).or_insert_with(|| crate::resource::placed_bytes(&desc))
    }

    /// The starts of the spans that overlap `[start, end)`, each taken to
    /// end where the next one starts: the last span that starts before
    /// `start`, if it reaches past it at full size, and every span that
    /// starts inside.
    fn overlapping(&self, start: u64, end: u64) -> Vec<u64> {
        let before = self
            .by_start
            .range(..start)
            .next_back()
            .filter(|(_, span)| span.0 > start)
            .map(|(at, _)| *at);
        before.into_iter().chain(self.by_start.range(start..end).map(|(at, _)| *at)).collect()
    }

    /// Slot `index` holds a view of a texture in `[start, end)`. `newer`:
    /// the title wrote it now, so the slots whose views cannot be there
    /// with it ([`Rule`]) are stale: they are returned, and forgotten.
    /// Otherwise (a draw made the slot from what it held), and under
    /// [`Rule::Never`], a view that clashes with other spans is left out.
    fn note(&mut self, index: u32, start: u64, end: u64, newer: bool) -> Vec<u32> {
        let same = |span: Option<&(u64, std::collections::BTreeSet<u32>)>| span.is_some_and(|s| s.0 == end);
        if self.by_slot.get(&index) == Some(&start) && same(self.by_start.get(&start)) {
            return Vec::new();
        }
        self.forget(index);
        if end <= start {
            return Vec::new();
        }
        let rule = self.rule;
        // The spans the view cannot be there with.
        let clashing: Vec<u64> = match rule {
            Rule::Start => head_clashes(&self.by_start, start, end, stale_by_footprint()),
            Rule::Overlap | Rule::Never => self.overlapping(start, end),
        };
        let mut stale = Vec::new();
        for at in clashing {
            if at == start && same(self.by_start.get(&at)) {
                continue;
            }
            if !newer || rule == Rule::Never {
                return stale;
            }
            if let Some((old_end, slots)) = self.by_start.remove(&at) {
                // The first of them are said with both spans, to tell a
                // replacement from a neighbour in one launch's log.
                static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
                    tracing::info!(
                        slot = index,
                        start = format_args!("{start:#x}"),
                        end = format_args!("{end:#x}"),
                        stale_start = format_args!("{at:#x}"),
                        stale_end = format_args!("{old_end:#x}"),
                        stale_slots = slots.len(),
                        rule = ?rule,
                        "a placed texture view makes older views of other memory stale"
                    );
                }
                for slot in slots {
                    self.by_slot.remove(&slot);
                    stale.push(slot);
                }
            }
        }
        self.by_start.entry(start).or_insert_with(|| (end, Default::default())).1.insert(index);
        self.by_slot.insert(index, start);
        stale
    }

    /// The view in slot `index` starts at level `first` of its texture; the
    /// memory of that and the smaller levels ends at `end`.
    fn shows(&mut self, index: u32, first: u32, end: u64) {
        self.first.insert(index, (first, end));
    }

    /// Whether slot `index`'s view is read from memory at or past `start`.
    fn reaches(&self, index: u32, start: u64) -> bool {
        self.first.get(&index).is_none_or(|&(_, end)| end > start)
    }

    /// The lowest level a view of the texture at `start` starts at.
    fn first_viewed(&self, start: u64) -> Option<u32> {
        self.by_start.get(&start)?.1.iter().filter_map(|slot| self.first.get(slot)).map(|&(first, _)| first).min()
    }

    /// The first span that starts inside `[start, end)` past the first
    /// [`HEAD`] bytes of it.
    fn next_start(&self, start: u64, end: u64) -> Option<u64> {
        self.by_start.range(start.saturating_add(HEAD)..end).next().map(|(at, _)| *at)
    }

    /// The slots that hold a view of the texture at `start`.
    fn slots_at(&self, start: u64) -> Vec<u32> {
        self.by_start.get(&start).map(|span| span.1.iter().copied().collect()).unwrap_or_default()
    }

    /// Slot `index` holds no placed texture view any more.
    fn forget(&mut self, index: u32) {
        self.first.remove(&index);
        let Some(start) = self.by_slot.remove(&index) else {
            return;
        };
        if let Some(span) = self.by_start.get_mut(&start) {
            span.1.remove(&index);
            if span.1.is_empty() {
                self.by_start.remove(&start);
            }
        }
    }

    /// The slots whose texture's memory overlaps `[start, end)`.
    fn slots_in(&self, start: u64, end: u64) -> Vec<u32> {
        self.overlapping(start, end)
            .iter()
            .filter_map(|at| self.by_start.get(at))
            .flat_map(|span| span.1.iter().copied())
            .filter(|&slot| self.reaches(slot, start))
            .collect()
    }

    /// The slots of the textures that hold bytes of `[start, end)`, for a
    /// write there: as [`Spans::slots_in`], but when a texture starts at
    /// `start` itself the one before it is left out (it ends where that
    /// one starts, and a request that fills a texture begins at its first
    /// byte: `slots_in` would name its neighbour with every such write).
    fn slots_holding(&self, start: u64, end: u64) -> Vec<u32> {
        if end <= start {
            return Vec::new();
        }
        let before = if self.by_start.contains_key(&start) {
            None
        } else {
            self.by_start.range(..start).next_back().filter(|(_, span)| span.0 > start).map(|(_, span)| span)
        };
        before
            .into_iter()
            .chain(self.by_start.range(start..end).map(|(_, span)| span))
            .flat_map(|span| span.1.iter().copied())
            .filter(|&slot| self.reaches(slot, start))
            .collect()
    }
}

/// Title memory written behind the guards' back whose bytes are there
/// (DirectStorage's reads into physical pages, at the addresses the title
/// has them mapped; `crate::watch::title_memory_written`), since a texture
/// pass last took the ranges ([`page_written`]). Kept apart from
/// [`REMAPPED`] so that what such writes do is counted by itself.
static PAGE_WRITTEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Since the start: such ranges kept for a pass; ranges dropped because no
/// pass took them; slots of placed textures that held bytes of them when a
/// pass took them; of those, the slots whose texture had been uploaded
/// before the write (out of the queue, or in it after an upload): they are
/// the ones that kept the bytes from before, and the ones made due when
/// `VICTORY_PAGE_WRITES` asks for it.
pub(crate) static PAGE_WRITES: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Frames from the pass that takes a written range to the look at its
/// slots: the levels of one texture arrive in a few requests, and a look
/// two frames on takes those of the next frame with it.
const PAGE_WRITE_AFTER: u64 = 2;

/// The bytes of a write the guards do not see are in title memory `[at,
/// at + len)`: the placed textures there changed with no descriptor
/// written and nothing mapped. Kept for the next texture pass
/// ([`HostHeap::texture_slots_page_written`]), as [`remapped`] keeps its
/// ranges; locks one mutex and calls nothing.
pub(crate) fn page_written(at: usize, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    /// Ranges kept until a pass takes them.
    const MOST: usize = 1 << 15;
    let (start, end) = (at as u64, at.saturating_add(len) as u64);
    if end <= SPANNED[0].load(Relaxed) || start >= SPANNED[1].load(Relaxed) {
        return;
    }
    let mut ranges = PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    PAGE_WRITES[0].fetch_add(1, Relaxed);
    if let Some(last) = ranges.last_mut()
        && last.1 == start
    {
        last.1 = end;
        return;
    }
    if ranges.len() >= MOST {
        PAGE_WRITES[1].fetch_add(ranges.len() as u64, Relaxed);
        ranges.clear();
    }
    ranges.push((start, end));
}

/// Title memory the runtime mapped, unmapped or is about to write since a
/// texture pass last took the ranges ([`remapped`]).
static REMAPPED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// The lowest start and the highest end of any span of [`Spans`] so far
/// (the start is `u64::MAX` until there is one): what the runtime does to
/// memory outside is none of the texture pass's business.
static SPANNED: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(0),
];

/// Since the start: slots whose view a newer view of other memory there
/// made stale; ranges of memory noted as mapped, unmapped or written;
/// ranges dropped because no pass took them; slots made due by such
/// ranges; and made slots whose memory was found unmapped (made null).
pub(crate) static STALE: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// When a view the title writes makes older views of other memory stale
/// ([`Rule`]): where it starts in the block of their smallest levels, by
/// default; `VICTORY_STALE_TEXTURES=0`: never, as before;
/// `VICTORY_STALE_TEXTURES=overlap`: wherever their spans overlap, the rule
/// until run 188.
fn stale_rule() -> Rule {
    static RULE: std::sync::OnceLock<Rule> = std::sync::OnceLock::new();
    *RULE.get_or_init(|| match std::env::var("VICTORY_STALE_TEXTURES").as_deref() {
        Ok("0") => Rule::Never,
        Ok("overlap") => Rule::Overlap,
        _ => Rule::Start,
    })
}

/// The runtime mapped or unmapped title memory `[at, at + len)`, or is
/// about to write it through the kernel (`crate::watch`): the placed
/// textures there may have arrived, gone, or changed with no descriptor
/// written. The range is kept for the next texture pass
/// ([`HostHeap::texture_slots_remapped`]). Called with the runtime's own
/// locks held: this locks one mutex of its own and calls nothing.
pub(crate) fn remapped(at: usize, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    /// Ranges kept until a pass takes them.
    const MOST: usize = 1 << 15;
    let (start, end) = (at as u64, at.saturating_add(len) as u64);
    if end <= SPANNED[0].load(Relaxed) || start >= SPANNED[1].load(Relaxed) {
        return;
    }
    let mut ranges = REMAPPED.lock().unwrap_or_else(|e| e.into_inner());
    STALE[1].fetch_add(1, Relaxed);
    // Pages are mapped one after the other.
    if let Some(last) = ranges.last_mut()
        && last.1 == start
    {
        last.1 = end;
        return;
    }
    if ranges.len() >= MOST {
        // No pass runs (no shader that picks textures by index is bound):
        // the slots there are looked at when they are due, as before.
        STALE[2].fetch_add(ranges.len() as u64, Relaxed);
        ranges.clear();
    }
    ranges.push((start, end));
}

/// Ranges of memory, those that touch made one (DexNom/VIctory 921d8d3b:
/// several threads map and write, some 5,000 ranges a frame, the same
/// textures' over and over, and each was looked up).
fn join(ranges: &mut Vec<(u64, u64)>) {
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 {
            return false;
        }
        last.1 = last.1.max(next.1);
        true
    });
}

/// Frames for which a slot a draw read through a table counts as a table's
/// slot ([`HostHeap::tabled`]).
const TABLED_FRAMES: u64 = 240;

/// Frames a write of a table's slot waits in the queue for the draw that
/// reads it, before the slot is taken for one shaders pick by index.
/// Frames as `crate::frame::current` counts them: in its opening cutscene
/// The title begins two or three of them per frame it presents
/// (435 begun in the 353 s of run 52's, for some 140 presented).
const TABLED_GRACE: u64 = 8;

/// Frames for which a record copied into a slot a draw read through a
/// table is left to such a draw ([`HostHeap::copied_tabled`]).
const COPIED_FRAMES: u32 = 8;

/// Frames a record copied into any other slot waits for one, before it is
/// taken for one shaders pick by index ([`HostHeap::copied_wait`]).
const COPIED_GRACE: u64 = 4;

/// In [`HostHeap::tabled`]: a draw read the slot in that frame.
const TABLED_READ: u32 = 1 << 31;

/// Whether a slot's table stamp ([`HostHeap::tabled`]: the frame a draw's
/// table last showed it, plus one, in 31 bits; 0 never) is later than frame
/// `cutoff`, seen from frame `frame`. A stamp without [`TABLED_READ`] counts
/// too (a table showed the slot; whether the shader read it then is not
/// known): the answer errs toward "used". For slot eviction
/// (`crate::resource::slot_evict`; from trustno1-coder/VIctory-NVIDIA
/// 64d4931b, its memory stack by skornuta, skornuta/victory-memory-stack
/// 57fb136, GPL-3.0).
pub(crate) fn seen_since(stamp: u32, cutoff: u64, frame: u64) -> bool {
    let stamp = stamp & !TABLED_READ;
    if stamp == 0 {
        return false;
    }
    let mask = !TABLED_READ;
    let now = (frame as u32).wrapping_add(1) & mask;
    let cut = (cutoff as u32).wrapping_add(1) & mask;
    // Ages back from now, in the stamps' 31 bits.
    let age = now.wrapping_sub(stamp) & mask;
    let limit = now.wrapping_sub(cut) & mask;
    age < limit
}

/// Since the start: writes of texture views into slots that count as a
/// table's (due later), and slots that left the queue because a draw read
/// them through a table.
pub(crate) static TABLED_WRITES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether slots draws read through tables leave the queue of textures
/// picked by index; `VICTORY_TABLED_TEXTURES=1` keeps them in it as
/// before.
fn tabled_out() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TABLED_TEXTURES").is_none_or(|v| v != "1"))
}

/// What the queue of textures picked by index knows of a title slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Waiting {
    /// The frame from which the slot is due.
    due: u64,
    /// The frame it was written in.
    written: u64,
    /// Which write of the queue put it here: the pass hands it back with
    /// what it did, so a slot written again meanwhile stays as written.
    write: u64,
    /// Looks in a row that found nothing to upload (its memory not mapped,
    /// or no more of it than at the last upload).
    looks: u8,
    /// Bytes of its memory that were mapped when it was last uploaded
    /// without all of it there; 0: not uploaded yet.
    mapped: u64,
    /// For a slot uploaded whole and looked at again
    /// ([`TextureQueue::recheck`]): where its memory is (address, bytes),
    /// the fingerprint it had at the upload, how many looks found it
    /// unchanged, and the frame of the upload. A fingerprint of 0: none.
    checked: (u64, u64, u64, u8, u64),
}

impl Waiting {
    /// What [`TextureQueue::recheck`] noted of it, with the bytes of its
    /// memory mapped then (0: uploaded whole), if it waits for such a look.
    fn checked(&self) -> Option<Checked> {
        let (at, len, print, looks, uploaded) = self.checked;
        (print != 0).then_some((at, len, print, looks, uploaded, self.mapped))
    }
}

/// Whether a texture uploaded while partly mapped is looked at again by
/// fingerprint and mapped bytes, as one uploaded whole is
/// (`VICTORY_RECHECK_PARTLY`; on by default, `=0` off, and `VICTORY_AB`
/// can flip it; measured here, two 900 s in-run A/Bs: +0.20 +- 1.09 and
/// +0.72 +- 0.99 ms of frame, a cost within the noise). Without it such a slot is looked at only for more of its memory
/// mapped: a title that fills or rewrites the part that is there (the
/// smaller levels of a texture streaming in) with no descriptor write kept
/// the host copy of the first upload. Ported from
/// nightmarecatt/VIctory-NVIDIA e3b717c7 (a fork of
/// trustno1-coder/VIctory-NVIDIA).
pub(crate) fn recheck_partly() -> bool {
    crate::toggled!("VICTORY_RECHECK_PARTLY")
}

/// Whether due texture slots are served in turns, a slot looked at before
/// and one never looked at ([`TextureQueue::due`]; on unless
/// `VICTORY_FAIR_DUE=0`).
fn fair_due() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FAIR_DUE").is_none_or(|v| v != "0"))
}

/// What the queue of textures picked by index holds of each title slot, read
/// without its lock: per slot, the write number of its entry (0: none),
/// stored under the lock whenever the queue changes, so a reader sees a state
/// the queue was in.
///
/// The title's recording threads, the heaps' records thread and the draws
/// note every slot record they make in the queue, under its lock, and most
/// of those takings change nothing: a slot made from a view the queue holds
/// stays as it is, and one that leaves a queue that does not hold it. With
/// [`queue_marks`] they look at the mark and leave the lock alone.
#[derive(Default)]
pub(crate) struct QueueMarks(Box<[std::sync::atomic::AtomicU64]>);

impl QueueMarks {
    fn new(count: usize) -> Self {
        QueueMarks((0..count).map(|_| std::sync::atomic::AtomicU64::new(0)).collect())
    }

    /// Under the queue's lock: slot `index` holds the entry of write
    /// `write` (0: none).
    fn set(&self, index: u32, write: u64) {
        if let Some(mark) = self.0.get(index as usize) {
            mark.store(write, std::sync::atomic::Ordering::Release);
        }
    }

    /// The write of slot `index`'s entry (0: none); `None`: not known here
    /// (past the marks), the queue knows.
    fn get(&self, index: u32) -> Option<u64> {
        Some(self.0.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// Whether the queue's marks ([`QueueMarks`]) spare its lock where taking it
/// would change nothing (`VICTORY_QUEUE_MARKS=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs: the marks are
/// kept either way).
///
/// Upstream trustno1-coder/VIctory-NVIDIA 2ff3e4a (`QueueMarks`, on by
/// default there; GPL-3.0): everyone waited 33-44 s for that lock in a run of
/// 150 s, against 3.8-5.2 s of the pass (coolfox-20261126-232343, -233017);
/// with this, its batched tells (`VICTORY_QUEUE_BATCH`, not ported) and
/// `VICTORY_STAGED_ASK_ALL=0`, the gameplay frame 39.5 -> 33.9 ms, p95 54 ->
/// 34.7 ("Chain z1"; no figure for the marks alone). The queue
/// ends in the same state: a reader that skips the lock does what it would
/// have done had it taken the lock at the moment it read the mark. The
/// waits it saves are mostly the recording threads' and the heaps' records
/// thread's; the submitting thread gains where it waits for those records.
fn queue_marks() -> bool {
    crate::asked!("VICTORY_QUEUE_MARKS")
}

/// [`queue_marks`] for a table's read of a texture slot alone
/// (`VICTORY_TABLED_BITS=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs: the marks are kept either way). A draw that
/// reads a texture slot through a table takes it out of the queue once a
/// frame, under the queue's lock, which the heap sync's threads note every
/// texture slot under; a slot the marks show is not queued has nothing to
/// take out.
///
/// Ported from ImTaneax/VIctory-RTX3050-4gb de30f886 (`TABLED_BITS`, on by
/// default there, over its per-slot `in_queue` bits, `VICTORY_SLOT_BITS`).
/// Measured there (bench/nightlog.md, 30.11. 19:35): in-run A/B, 20 s
/// phases, mean frame time off 124 / 131 / 174 / 128 / 130 / 121 ms, on 109
/// / 144 / 143 / 133 / 119 / 118 ms: 4 of 6 pairs faster, -7 ms on average
/// (a tendency, not a clear result). Its other half, the five places that
/// queue slots through `changed()` setting their bit too, is not needed
/// here: [`TextureQueue::put`] and [`TextureQueue::take_out`] set the marks
/// for every change of the queue.
fn tabled_bits() -> bool {
    crate::asked!("VICTORY_TABLED_BITS")
}

/// Since the last frame line: takings of the queue's lock left out by
/// [`queue_marks`], by place: a table's read, a slot's record, slots found
/// stale.
static NOT_TAKEN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The queue's lock was not taken at place `site` (of [`NOT_TAKEN`]), as
/// nothing would have changed; counted by the thread in batches (hundreds of
/// thousands of times in five seconds, on many threads at once).
fn not_taken(site: usize) {
    const BATCH: u32 = 64;
    thread_local! {
        static N: std::cell::Cell<[u32; 3]> = const { std::cell::Cell::new([0; 3]) };
    }
    N.with(|n| {
        let mut counts = n.get();
        counts[site] += 1;
        if counts[site] >= BATCH {
            NOT_TAKEN[site].fetch_add(u64::from(counts[site]), std::sync::atomic::Ordering::Relaxed);
            counts[site] = 0;
        }
        n.set(counts);
    });
}

/// [`NOT_TAKEN`], taken, for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn queue_not_taken() -> [u64; 3] {
    [0, 1, 2].map(|i| NOT_TAKEN[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The queue of title slots whose texture view waits to be brought up to
/// date for shaders that pick textures by index: which are due, and in
/// which order (no host heap needed, so it is tested without one).
#[derive(Default)]
pub(crate) struct TextureQueue {
    slots: std::collections::BTreeMap<u32, Waiting>,
    writes: u64,
    /// Slots held back because the card had no room for the host copy
    /// they need ([`TextureQueue::hold`]), each with the write it was
    /// held as.
    held: std::collections::BTreeMap<u32, u64>,
    /// What `slots` holds, for reading without the lock (the host heap
    /// keeps the same; none in a queue made without a heap).
    marks: std::sync::Arc<QueueMarks>,
}

impl TextureQueue {
    /// An empty queue whose marks are `marks`.
    fn with_marks(marks: std::sync::Arc<QueueMarks>) -> Self {
        TextureQueue { marks, ..Default::default() }
    }

    /// Slot `index` holds `waiting` now.
    fn put(&mut self, index: u32, waiting: Waiting) {
        self.marks.set(index, waiting.write);
        self.slots.insert(index, waiting);
    }

    /// Slot `index` leaves the queue; whether it was there.
    fn take_out(&mut self, index: u32) -> bool {
        let was = self.slots.remove(&index).is_some();
        if was {
            self.marks.set(index, 0);
        }
        was
    }

    /// A texture view was written into slot `index` in `frame`, due from
    /// frame `due`. `seen`: it was not written, a draw or the pass made
    /// the host slot from a view the queue may hold already, which then
    /// stays as it is.
    fn written(&mut self, index: u32, frame: u64, due: u64, seen: bool) {
        if seen && self.slots.contains_key(&index) {
            return;
        }
        self.writes += 1;
        let write = self.writes;
        self.put(index, Waiting { due, written: frame, write, looks: 0, mapped: 0, checked: (0, 0, 0, 0, 0) });
    }

    fn remove(&mut self, index: u32) {
        self.take_out(index);
    }

    /// Up to `max` slots due at `frame`, each with its write number, in
    /// the order to serve them:
    /// - the ones looked at before (their memory was not mapped, or only
    ///   part of it), newest write first: the look is a query, and memory
    ///   that has arrived since is what the title streamed in last;
    /// - the others, the newest write first and the oldest next, in turns:
    ///   slot order served the low slots of a backlog of 25,000-40,000
    ///   while the textures of the shot on screen waited (run 52: 98% of
    ///   the drawn pixels had no colour texture in the first 3D frames);
    /// - the two kinds one after the other, a slot looked at before first
    ///   (`VICTORY_FAIR_DUE=0`: all those looked at before first, as
    ///   before). With them all first, a backlog of thousands of slots
    ///   streaming in a part at a time filled every pass in the opening
    ///   cutscene, which the pass's time then cut, and slots never looked
    ///   at waited 300 to 1,500 frames: faces whose textures are picked by
    ///   index read an empty slot (black) or an older view (red, noise).
    ///
    /// (The pass takes them by [`TextureQueue::due_and_census`] and orders
    /// them out of the lock; this is that in one call, for the tests.)
    #[cfg(test)]
    fn due(&self, frame: u64, max: usize) -> Vec<(u32, u64)> {
        let (due, _) = self.due_and_census(frame);
        due.order(max)
    }

    /// [`TextureQueue::due`]'s slots, not in order yet, and
    /// [`TextureQueue::census`], in one look at every slot: what the queue's
    /// lock is held for. The order is made after it is let go
    /// ([`Due::order`]). Ordered under the lock, the queue of some 40,000
    /// slots in the first gameplay area kept it 1-5 ms a pass, and the
    /// title's recording threads, whose every descriptor copy notes its slot
    /// here, waited that long behind it (run timeline, 2026-11-26).
    fn due_and_census(&self, frame: u64) -> (Due, [u64; 5]) {
        let mut due = Due::default();
        let mut c = [self.slots.len() as u64, 0, 0, 0, 0];
        for (&index, w) in &self.slots {
            if w.mapped > 0 {
                c[3] += 1;
            } else if w.looks > 0 {
                c[2] += 1;
            }
            if w.due <= frame {
                c[1] += 1;
                c[4] = c[4].max(frame.saturating_sub(w.written));
                if w.looks > 0 || w.mapped > 0 {
                    // (Only these can wait for a look again: `recheck`
                    // leaves a look, `partly` some bytes mapped.)
                    due.again.push((w.written, index, w.write, w.checked()));
                } else {
                    due.fresh.push((w.written, index, w.write));
                }
            }
        }
        (due, c)
    }
}

/// What [`TextureQueue::recheck`] noted of an uploaded slot: where its
/// memory is (address, bytes), its fingerprint, the looks that found it
/// unchanged, the frame of the upload, and the bytes of its memory mapped
/// then (0: uploaded whole; else [`recheck_partly`]).
pub(crate) type Checked = (u64, u64, u64, u8, u64, u64);

/// The slots due, taken from the queue ([`TextureQueue::due_and_census`]):
/// (frame written, slot, write number) of those looked at before, with what
/// [`TextureQueue::checked`] says of them, and of the others.
#[derive(Default)]
struct Due {
    again: Vec<(u64, u32, u64, Option<Checked>)>,
    fresh: Vec<(u64, u32, u64)>,
}

impl Due {
    /// Up to `max` of them, in the order [`TextureQueue::due`] serves them.
    fn order(self, max: usize) -> Vec<(u32, u64)> {
        self.ordered(max).0
    }

    /// [`Due::order`], and beside each slot what [`TextureQueue::checked`]
    /// said of it when they were taken.
    fn ordered(self, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
        let Due { mut again, mut fresh } = self;
        // By the number of the write, counted over the run.
        again.sort_unstable_by_key(|a| std::cmp::Reverse(a.2));
        fresh.sort_unstable_by_key(|a| std::cmp::Reverse(a.2));
        let mut fresh_order: Vec<(u32, u64, Option<Checked>)> = Vec::with_capacity(fresh.len().min(max));
        let (mut new, mut old) = (0, fresh.len());
        while new < old && fresh_order.len() < max {
            fresh_order.push((fresh[new].1, fresh[new].2, None));
            new += 1;
            if new < old && fresh_order.len() < max {
                old -= 1;
                fresh_order.push((fresh[old].1, fresh[old].2, None));
            }
        }
        let mut again_order = again.iter().map(|&(_, index, write, knew)| (index, write, knew));
        let mut order: Vec<(u32, u64, Option<Checked>)>;
        if !fair_due() {
            order = again_order.collect();
            order.extend(fresh_order);
        } else {
            let mut fresh_order = fresh_order.into_iter();
            order = Vec::with_capacity(max.min(fresh.len() + again.len()));
            while order.len() < max {
                let (a, b) = (again_order.next(), fresh_order.next());
                if a.is_none() && b.is_none() {
                    break;
                }
                order.extend(a);
                order.extend(b);
            }
        }
        order.truncate(max);
        order.into_iter().map(|(index, write, knew)| ((index, write), knew)).unzip()
    }
}

/// What the pass over textures picked by index found of a slot it took, as
/// told to the queue ([`HostHeap::texture_slots_told`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Told {
    /// Up to date ([`HostHeap::texture_slot_done`]): due again from frame
    /// `.0` with `.1` bytes of its memory there, or not until written.
    Done(Option<(u64, u64)>),
    /// Uploaded, looked at again ([`HostHeap::texture_slot_recheck`]): from
    /// frame, and what is looked at ([`Checked`]).
    Recheck(u64, Checked),
    /// Nothing to upload now ([`HostHeap::texture_slot_later`]): frame, most.
    Later(u64, u64),
    /// No room on the card ([`HostHeap::texture_slot_held`]): until frame.
    Held(u64),
}

/// Since the last frame line: takings of the queue's lock for tells of the
/// pass a batch at a time ([`HostHeap::texture_slots_told`]), and the slots
/// told in them.
static TOLD: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// For the frame line (`crate::host::split_line`): [`TOLD`] per frame, when
/// any.
#[cfg(feature = "diagnostics")]
pub(crate) fn told_line(frames: f64) {
    let [takes, slots] = [0, 1].map(|i| TOLD[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if takes == 0 {
        return;
    }
    let f = frames.max(1e-9);
    tracing::info!(
        "texture queue per frame: {:.1} slots told in {:.1} takings of its lock (VICTORY_QUEUE_BATCH)",
        slots as f64 / f,
        takes as f64 / f,
    );
}

impl TextureQueue {
    /// What the pass found of slot `index` (handed out with `write`), as the
    /// host heap's `texture_slot_*` tell it.
    fn told(&mut self, index: u32, write: u64, what: Told) {
        match what {
            Told::Done(Some((frame, mapped))) => self.partly(index, write, frame, mapped),
            Told::Done(None) => self.done(index, write),
            Told::Recheck(due, checked) => self.recheck(index, write, due, checked),
            Told::Later(frame, most) => self.later(index, write, frame, most),
            Told::Held(due) => self.hold(index, write, due),
        }
    }

    /// The entry of `index` if it is still the write the pass was handed.
    fn same(&mut self, index: u32, write: u64) -> Option<&mut Waiting> {
        self.slots.get_mut(&index).filter(|w| w.write == write)
    }

    /// Slot `index` is up to date: out of the queue until written again.
    fn done(&mut self, index: u32, write: u64) {
        if self.same(index, write).is_some() {
            self.take_out(index);
        }
    }

    /// Nothing to upload at slot `index` now: looked at again after 1, 2,
    /// 4, ... frames, at most `most`.
    fn later(&mut self, index: u32, write: u64, frame: u64, most: u64) {
        if let Some(w) = self.same(index, write) {
            w.due = frame + (1u64 << w.looks.min(16)).min(most.max(1));
            w.looks = w.looks.saturating_add(1);
        }
    }

    /// The card has no room for the host copy slot `index` needs: it is
    /// not handed out again before frame `due`, or before the card has
    /// room again ([`TextureQueue::room`]). Nothing else of it changes: it
    /// is not a slot "waiting for its memory", and when it is due it has
    /// its old place among the slots never looked at. (It stayed due, so
    /// every pass on a full card looked at the same few hundred slots
    /// again and stopped there, and the slots behind them were never
    /// reached: the ones whose host copy exists and only wants bringing up
    /// to date, and the ones whose memory went, which is what lets host
    /// copies go and makes room.)
    fn hold(&mut self, index: u32, write: u64, due: u64) {
        if let Some(w) = self.same(index, write) {
            w.due = w.due.max(due);
            self.held.insert(index, write);
        }
    }

    /// The card has room again at `frame`: the slots held back for lack of
    /// it are due now, as if they had never been held. Returns how many.
    fn room(&mut self, frame: u64) -> usize {
        let held = std::mem::take(&mut self.held);
        let mut back = 0;
        for (index, write) in held {
            if let Some(w) = self.same(index, write) {
                w.due = w.due.min(frame);
                back += 1;
            }
        }
        back
    }

    /// Slot `index` was uploaded with `mapped` bytes of its memory there,
    /// not all of it: looked at again from frame `due`.
    fn partly(&mut self, index: u32, write: u64, due: u64, mapped: u64) {
        if let Some(w) = self.same(index, write) {
            (w.due, w.looks, w.mapped) = (due, 0, mapped.max(1));
            // (A look noted before is not of this upload.)
            if recheck_partly() {
                w.checked = (0, 0, 0, 0, 0);
            }
        }
    }

    /// Slot `index` was uploaded from memory `at` (address, bytes) with
    /// fingerprint `print` (`checked`): looked at again from frame `due`,
    /// for a title that fills a texture's memory after it wrote the view
    /// (the `looks`-th such look; `uploaded` is the upload's frame; `mapped`
    /// the bytes of its memory there then, 0 for all of it).
    fn recheck(&mut self, index: u32, write: u64, due: u64, checked: Checked) {
        if let Some(w) = self.same(index, write) {
            let (at, len, print, looks, uploaded, mapped) = checked;
            (w.due, w.looks, w.mapped) = (due, 1, mapped);
            w.checked = (at, len, print, looks, uploaded);
        }
    }

    /// What [`TextureQueue::recheck`] noted of slot `index`, if it is
    /// waiting for such a look.
    fn checked(&self, index: u32) -> Option<Checked> {
        self.slots.get(&index).and_then(Waiting::checked)
    }

    /// The memory slot `index`'s texture lies in was mapped, unmapped or
    /// written in `frame`: the slot is looked at from frame `due` as one
    /// written now, whatever was known of it (a pass at work on it does
    /// not take it out).
    fn changed(&mut self, index: u32, frame: u64, due: u64) {
        self.writes += 1;
        let write = self.writes;
        let due = self.slots.get(&index).map_or(due, |w| w.due.min(due));
        self.put(index, Waiting { due, written: frame, write, looks: 0, mapped: 0, checked: (0, 0, 0, 0, 0) });
    }

    /// Bytes of slot `index`'s memory that were mapped at its last upload
    /// (0: not uploaded, or all of it was).
    fn mapped(&self, index: u32) -> u64 {
        self.slots.get(&index).map_or(0, |w| w.mapped)
    }

    /// For the frame line (made with the slots due, by
    /// [`TextureQueue::due_and_census`]): slots in the queue; of them due at `frame`;
    /// waiting for their memory (looked at, never uploaded); uploaded in
    /// part; and the frames the oldest due one has waited since its write.
    #[cfg(test)]
    fn census(&self, frame: u64) -> [u64; 5] {
        let mut c = [self.slots.len() as u64, 0, 0, 0, 0];
        for w in self.slots.values() {
            if w.mapped > 0 {
                c[3] += 1;
            } else if w.looks > 0 {
                c[2] += 1;
            }
            if w.due <= frame {
                c[1] += 1;
                c[4] = c[4].max(frame.saturating_sub(w.written));
            }
        }
        c
    }
}

/// Whether `view` is of a texture the title may fill itself: a texture it
/// placed in memory, or a texture object.
pub(crate) fn is_texture_view(view: &View) -> bool {
    match view {
        View::Placed(false, resource, _) => resource[0] != 1,
        View::Shader(r, _) => crate::resource::buffer_bytes(*r as crate::object::This).is_none(),
        _ => false,
    }
}

/// Buffer views left null because the host would refuse them
/// ([`buffer_view_ok`]), since the start.
pub(crate) static REFUSED_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the host device is gone, and why (the first time it is asked
/// after that): for passes that make many views, to name the one that did
/// it.
pub(crate) fn device_removed() -> Option<String> {
    let host = host()?;
    // SAFETY: a plain query.
    let reason = unsafe { host.device.GetDeviceRemovedReason() };
    reason.err().map(|e| e.to_string())
}

/// Writes of title view-heap slots with a placed texture view and with a
/// view of a texture object, since the start (diagnostic counts).
pub(crate) static PLACED_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static OBJECT_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bytes per element of a buffer view, as the console's descriptor holds
/// them for indexed reads (structured: the stride; raw: 1, the index is the
/// byte; typed: the format's); `None` if `view` is not a buffer view.
fn view_stride(view: &View) -> Option<u32> {
    let (stride, raw, format) = view_elements(view)?;
    Some(if stride > 0 {
        stride
    } else if raw {
        1
    } else {
        crate::resource::element(format).map_or(0, |(bytes, _)| bytes as u32)
    })
}

/// What else the table of strides says of a typed buffer view of an integer
/// format (`victory_shader::emit::VIEW_INTEGER`); 0 for any other view.
fn view_kind(view: &View) -> u32 {
    use victory_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
    match view_elements(view) {
        Some((0, false, 3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62)) => VIEW_INTEGER,
        Some((0, false, 4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64)) => VIEW_INTEGER | VIEW_SIGNED,
        _ => 0,
    }
}

/// A buffer view's structure stride, whether it is raw, and its format;
/// `None` if `view` is not a buffer view.
fn view_elements(view: &View) -> Option<(u32, bool, u32)> {
    const BUFFER: u32 = 1;
    let (words, unordered): (&[u32; 10], bool) = match view {
        View::Shader(_, Some(d)) if d[1] == BUFFER => (d, false),
        View::Unordered(_, _, Some(d)) if d[1] == BUFFER => (d, true),
        View::Placed(unordered, resource, d) if resource[0] == BUFFER => {
            (d[..10].try_into().ok()?, *unordered)
        }
        _ => return None,
    };
    // SAFETY: buffer views' union members.
    Some(unsafe {
        if unordered {
            let d = uav_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        } else {
            let d = srv_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        }
    })
}

/// Whether a buffer view that begins `offset` bytes into its host copy begins
/// where no host view can: raw views begin on 16 bytes, others on a multiple
/// of their elements (`stride` of a structured one, which is made raw where it
/// can be, `element` of a typed one). The console's begin on any dword, and
/// the title puts parameter blocks at ring positions: a raw view of 128 bytes
/// at 8 (the colour table bakes'), structured ones of elements that are no
/// divisor of their place (the culling's 456-byte constants). Such a view gets
/// a copy of its own bytes ([`crate::shadow::exact`]). (A typed view of
/// 12-byte elements at a multiple of 16 that is none of 12 is one of them: it
/// was passed over, and stayed null.)
fn off_elements(offset: u64, stride: u32, raw: bool, element: u64) -> bool {
    if raw {
        !offset.is_multiple_of(16)
    } else if stride > 0 {
        !offset.is_multiple_of(16) && !offset.is_multiple_of(u64::from(stride))
    } else {
        element > 0 && !offset.is_multiple_of(element)
    }
}

/// Whether `view` has a raw twin when its host slot is made ([`raw_twins`]):
/// a buffer view or a constant buffer's.
fn twinned(view: &View) -> bool {
    matches!(view, View::Constant(..)) || view_elements(view).is_some()
}

/// Whether views off their copy's elements get a copy of their own bytes. On by
/// default; `VICTORY_VIEW_BYTES=0` leaves them null, as before.
fn view_bytes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_BYTES").is_none_or(|v| v != "0"))
}

/// The copy the buffer view of `[start, start + len)` is made on: `shadow`, the one
/// its buffer has, or one of the view's own bytes ([`off_elements`]).
fn view_home(
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    start: u64,
    len: u64,
    (stride, raw, format): (u32, bool, u32),
) -> std::sync::Arc<crate::shadow::Shadow> {
    let Some(offset) = shadow.offset_in(start).map(|_| shadow.offset(start)) else {
        return shadow;
    };
    if !view_bytes() {
        return shadow;
    }
    let element = crate::resource::element(format).map_or(0, |(bytes, _)| bytes);
    if !off_elements(offset, stride, raw, element) {
        return shadow;
    }
    crate::shadow::exact(start, len).unwrap_or_else(|| {
        // Made on its buffer's copy, where a later make may find one of
        // its own: not kept across recordings ([`make_stamped`]).
        NOT_EXACT.set(true);
        shadow
    })
}

/// For device-removed reports: what the slots of the title's view heap that
/// the words of user data may name hold now ([`crate::host::indirects`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe_slots(words: &[u32]) -> Vec<(usize, u32, String)> {
    super::with_view_heap(|host| {
        crate::host::indirects::slots(words, host.count, 6)
            .into_iter()
            .take(24)
            .map(|(word, slot)| (word, slot, host.describe_slot(slot).unwrap_or_default()))
            .collect()
    })
    .unwrap_or_default()
}

/// For `crate::book`: the bytes of up to `n` descriptors of the view heap from
/// slot `at` on (from the first twin on, where `at` lies before it and past
/// the others), as the card's heap has them: the first slot, the bytes, and
/// the slot behind the last one worth reading.
#[cfg(feature = "diagnostics")]
pub(crate) fn shown_bytes(at: u32, n: u32) -> Option<(u32, Vec<u8>, u32)> {
    super::with_view_heap(|host| {
        let own = host.count + host.dynamic;
        let end = if host.raw == 0 { own } else { host.raw + own };
        let at = if at >= own && at < host.raw { host.raw } else { at };
        let stop = if at < own { own } else { end };
        let n = n.min(stop.saturating_sub(at));
        if n == 0 || host.step != 32 {
            return None;
        }
        let mut bytes = vec![0u8; n as usize * 32];
        crate::host::read_into(host.cpu(at).ptr as *const u8, &mut bytes).then_some((at, bytes, end))
    })?
}

/// For `crate::book`: what our books say of a slot of the view heap.
#[cfg(feature = "diagnostics")]
pub(crate) fn slot_story(slot: u32) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::core::Interface;
    super::with_view_heap(|host| {
        let (index, twin) = if host.raw != 0 && slot >= host.raw { (slot - host.raw, true) } else { (slot, false) };
        let mut text = if index < host.count {
            format!("title slot {index}, made from {}", host.describe_slot(index).unwrap_or_default())
        } else {
            let taken = host.next.lock().unwrap_or_else(|e| e.into_inner()).1.get((index - host.count) as usize);
            format!("dynamic slot {} (taken {taken:?})", index - host.count)
        };
        if twin {
            let made = host.twins.get(index as usize).map(|t| t.load(Relaxed));
            text.push_str(&format!(", its raw twin (made {made:?})"));
        }
        if let Some(at) = host.written.get(slot as usize) {
            text.push_str(&format!(", written last at {:.1} s", f64::from(at.load(Relaxed)) / 1e3));
        }
        let before = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).get(&index).copied();
        if let Some((was, at, (started, finished), by)) = before {
            let what = match view_at(was as u32, (was >> 32) as u32) {
                _ if was == 0 => "nothing (or the neutral texture)".into(),
                None => "a view that is gone".into(),
                Some(view) => format!("{view:?}").chars().take(160).collect::<String>(),
            };
            text.push_str(&format!(
                ", changed ({by}) at {:.3} s with submissions {started} begun and {finished} finished, showed before: {what}",
                at as f64 / 1e3
            ));
        }
        let kept = host.kept_in(index);
        match kept {
            None => text.push_str(", holds nothing"),
            Some(resource) => {
                // SAFETY: a resource the slot holds.
                let d = unsafe { resource.GetDesc() };
                let gpu = if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
                    // SAFETY: as above.
                    unsafe { resource.GetGPUVirtualAddress() }
                } else {
                    0
                };
                text.push_str(&format!(
                    ", holds {:#x}: dimension {} {}x{}x{} levels {} f{} at {gpu:#x}, {} references",
                    resource.as_raw() as usize,
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::references(&resource)
                ));
            }
        }
        text
    })
    .unwrap_or_default()
}

/// Host heaps' GPU ranges (start, bytes, bytes per slot, sampler), for
/// device-removed reports: a shader indexing a heap past its end faults.
static GPU_RANGES: Mutex<Vec<(u64, u64, u64, bool)>> = Mutex::new(Vec::new());

/// For device-removed reports: where host GPU address `va` lies against
/// the host descriptor heaps.
pub(crate) fn near_heaps(va: u64) -> String {
    let ranges = GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for &(start, bytes, step, sampler) in ranges.iter() {
        let kind = if sampler { "sampler" } else { "view" };
        let place = if va < start {
            format!("{:#x} below", start - va)
        } else if va < start + bytes {
            format!("inside, slot {}", (va - start) / step)
        } else {
            format!("{:#x} past its end (slot {})", va - start - bytes, (va - start) / step)
        };
        text.push_str(&format!("; {kind} heap {start:#x}+{bytes:#x}: {place}"));
    }
    text
}

/// Which dynamic slots are taken, a bit each, searched a word at a time.
///
/// A slot at a time, a table that found no run walked the whole ring under
/// the lock every recording thread needs; on a host whose view heaps stop
/// at [`PORTABLE_VIEWS`] the dynamic slots are few and fragment, and a
/// frame that refused 2,200 tables searched for 558 ms of its recording
/// threads' time (RTX 3080, in the source fork).
pub(crate) struct Taken {
    words: Vec<u64>,
    len: usize,
}

impl Taken {
    fn new(len: usize) -> Self {
        Self { words: vec![0; len.div_ceil(64)], len }
    }

    /// Whether slot `at` is taken; `None` past the end.
    #[cfg(any(test, feature = "diagnostics"))]
    fn get(&self, at: usize) -> Option<bool> {
        (at < self.len).then(|| self.words[at / 64] >> (at % 64) & 1 != 0)
    }

    /// The first of `n` (one or more) free slots in a row within
    /// `[from, to)`: the lowest such start, as a slot-at-a-time walk finds.
    fn find(&self, from: usize, to: usize, n: usize) -> Option<usize> {
        let to = to.min(self.len);
        let mut run = 0usize;
        let mut at = from;
        while at < to {
            let bit = at % 64;
            let span = (64 - bit).min(to - at);
            let mask = if span == 64 { u64::MAX } else { (1u64 << span) - 1 };
            let word = (self.words[at / 64] >> bit) & mask;
            if word == 0 {
                run += span;
                if run >= n {
                    return Some(at + span - run);
                }
                at += span;
            } else if word == mask {
                run = 0;
                at += span;
            } else {
                // Free slots up to the first taken one, then past the taken
                // ones (the bits above `span` are clear in `word`).
                let free = word.trailing_zeros() as usize;
                run += free;
                if run >= n {
                    return Some(at + free - run);
                }
                let held = (!(word >> free)).trailing_zeros() as usize;
                run = 0;
                at += free + held;
            }
        }
        None
    }

    /// Marks `[from, to)` taken or free; how many changed.
    fn set(&mut self, from: usize, to: usize, taken: bool) -> usize {
        let to = to.min(self.len);
        let mut changed = 0;
        let mut at = from;
        while at < to {
            let bit = at % 64;
            let span = (64 - bit).min(to - at);
            let mask = (if span == 64 { u64::MAX } else { (1u64 << span) - 1 }) << bit;
            let word = &mut self.words[at / 64];
            if taken {
                changed += (!*word & mask).count_ones() as usize;
                *word |= mask;
            } else {
                changed += (*word & mask).count_ones() as usize;
                *word &= !mask;
            }
            at += span;
        }
        changed
    }
}

/// The host's limit for shader-visible view heaps on resource binding
/// tiers 1 and 2; tier 3 hardware may take more.
const PORTABLE_VIEWS: u32 = 1_000_000;

/// The size of every host view heap on a host that takes more than
/// [`PORTABLE_VIEWS`] (AMD): the title's heap (a little over 1,000,000
/// views in the retail game) plus [`DYNAMIC`] fits with room to spare, and
/// the last slot is the null slot every view index at or past it reads.
const UNCAPPED_VIEWS: u32 = 1 << 21;

/// Where the raw twins of the title's slots start in a heap that has them
/// ([`raw_twins`]): past every slot a title's heap and the dynamic ones take.
const RAW_TWINS: u32 = 1 << 21;

/// Whether view heaps keep a raw twin of every buffer view of the title's
/// slots, which shaders read that pick buffers by an index they compute
/// (`victory_shader::emit::raw_views` says why; `VICTORY_RAW_VIEWS=0`: they
/// read the title's slots themselves, as before). Needs a host that takes
/// heaps of 2^22 views.
fn raw_twins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_VIEWS").is_none_or(|v| v != "0"))
}

/// Whether view heaps hold raw twins on this host ([`probe_view_limit`]:
/// [`raw_twins`] asked and a heap of 2^22 views made). Off on NVIDIA, whose
/// heaps hold 2^20: no shader reads a twin then, and lists' views make none
/// ([`HostHeap::make_listed`]).
static TWINS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Picks, once, the null slot at the end of every host view heap and tells
/// the translator now (`set_view_heap_limit`) instead of when the title's
/// heap is made: a shader keeps the limit it was translated with, and the
/// title makes 25 pipelines (their shaders translated at once) before it
/// makes its view heap. Called before a shader is translated and before a
/// view heap is made.
///
/// Every host clamps. A host that caps view heaps at [`PORTABLE_VIEWS`]
/// (NVIDIA) hung on a view index past the heap; one that does not (AMD
/// RDNA3, RX 7900 XT) took a page fault and removed the device on entering
/// the world: a compute program read view slot 16,777,088 (0xffff80) of a
/// heap of 1,507,328, past its end. Unclamped, that index is undefined on
/// any host.
pub(crate) fn probe_view_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(host) = host() else { return };
        let fits = |count: u32| {
            // SAFETY: plain heap creation; the heap is released at once.
            let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            made.is_ok()
        };
        let twins = raw_twins() && fits(2 * RAW_TWINS);
        if twins {
            victory_shader::emit::set_raw_views(RAW_TWINS);
        }
        TWINS_ON.store(twins, std::sync::atomic::Ordering::Relaxed);
        // (The twins lie past the null slot.)
        let views = if twins {
            RAW_TWINS
        } else if fits(UNCAPPED_VIEWS) {
            UNCAPPED_VIEWS
        } else {
            PORTABLE_VIEWS
        };
        tracing::info!(
            views,
            raw_twins = twins,
            "host view heaps hold {views} views; view indices are clamped to the null slot at the end from the first shader on"
        );
        victory_shader::emit::set_view_heap_limit(views - 1);
    });
}

/// Slots past the title's in a view heap, for tables a draw needs made
/// afresh (constant buffers copied per draw). A list holds the slots it
/// took until it is reset (its submissions have run) or released.
/// 2^16 ran out in the world ("no free dynamic descriptor slots", run 11;
/// upstream PR #336 takes 2^18). On a host heap capped at 1,000,000 views
/// (NVIDIA) these come out of the title's slots, whose highest seen is
/// about 720,000: 2^17 left 868,000 of them, and ran out in the opening
/// cutscene (a frame asks for up to 16,000 tables while the frame before
/// still holds its own; a draw refused its table read slots never made
/// for it, and the card stopped within frames). 2^18 leaves 737,000; a
/// table past them is made afresh in these slots like any other.
pub(crate) const DYNAMIC: u32 = 1 << 18;

/// [`DYNAMIC`] for a heap of `count` title slots whose null slot is `null`
/// (0: none): up to four times as many where the host heap has the room (a
/// host that takes more than [`PORTABLE_VIEWS`]; `VICTORY_DYNAMIC_SLOTS`
/// sets the most). 2^18 ran out in the title's bigger places (session
/// play-1125-0127: 27,000 to 35,000 tables a frame, up to 3,285 of them
/// refused, with 2,639 indirect draws and dispatches).
fn dynamic_slots(count: u32, null: u32) -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var("VICTORY_DYNAMIC_SLOTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(DYNAMIC << 2)
    });
    if null < PORTABLE_VIEWS {
        // LOCAL (NVIDIA, 11/25): a host heap capped at 1,000,000 views ran
        // these out with the fast settings (THIN: 1,100-4,800 of 12,000-16,600
        // tables a frame refused, each a dropped draw). `VICTORY_DYNAMIC_SLOTS`
        // takes more of them from the title's slots kept in place (tables
        // past those are made afresh here anyway), at most half the heap.
        static CAPPED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        return *CAPPED.get_or_init(|| {
            let asked = std::env::var("VICTORY_DYNAMIC_SLOTS").ok().and_then(|v| v.trim().parse::<u32>().ok());
            // With `VICTORY_CBV_IN_PLACE` the tables made afresh for their
            // constant buffer views (two thirds of them) need none, and fewer
            // slots leave more of the title's in place: down to 2^16 asked.
            let least = if cbv::on() { DYNAMIC >> 2 } else { DYNAMIC };
            let slots = asked.unwrap_or(DYNAMIC).clamp(least, null / 2);
            if slots != DYNAMIC {
                tracing::warn!(slots, title_in_place = null - slots, "LOCAL dynamic descriptor slots on a capped view heap");
            }
            slots
        });
    }
    null.saturating_sub(count).min(most).max(DYNAMIC)
}

/// Whether the recording threads take dynamic slots for their tables a
/// block at a time (`VICTORY_DYN_BLOCKS=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs).
///
/// Every fresh table took the heap's one lock of its dynamic slots
/// ([`HostHeap::dynamic`]), shared by every recording thread, and every
/// table given back took it again (docs/bind-audit.md, "Not done"). With
/// the switch a thread takes [`BLOCK`] slots at once and hands its tables
/// of up to [`BLOCK_TABLE`] slots out of them under a lock of its own (one
/// of [`BLOCK_STRIPES`], by the thread's turn, [`crate::striped::slot`]);
/// the heap's lock is taken once a block. A list's tables go back under
/// one take of it ([`HostHeap::release_all`]).
///
/// Exact as to slots: a table's slots go back when its list has run, as
/// before, a table at a time (no count per block is needed: a block's
/// slots are taken in the heap's set from the start, those it hands out
/// are the table's, and what it did not hand out goes back when it is
/// given up). What changes is where a table lies in the heap (the same
/// descriptors in other slots). Room: the blocks hold at most
/// `BLOCK_STRIPES * BLOCK` slots no table took (8,192 of the 262,144 or
/// more); no block is taken while fewer than one slot in [`BLOCK_ROOM`] is
/// free, and before a table would be refused every block gives back what
/// it holds and the search is made again, so a table is refused only when
/// the slots without any block would have refused it too (up to where
/// earlier tables lie). Counted on the frame line ([`blocks_line`]).
pub(crate) fn dyn_blocks() -> bool {
    crate::asked!("VICTORY_DYN_BLOCKS")
}

/// Dynamic slots a thread takes at once ([`dyn_blocks`]).
const BLOCK: u32 = 512;

/// The longest table handed out of a block; longer ones are placed the old
/// way (a block ends with less than this unused when the next table does
/// not fit).
const BLOCK_TABLE: u32 = BLOCK / 4;

/// Blocks a heap holds at once, one a thread by its turn.
const BLOCK_STRIPES: usize = 16;

/// No block is taken while fewer than one dynamic slot in this many is free.
const BLOCK_ROOM: u32 = 8;

/// A view heap with fewer than one dynamic slot in this many free is short
/// of them ([`slots_short`]).
const SHORT_SHARE: u32 = 8;

/// When a view heap was last short of dynamic slots (fewer than one in
/// [`SHORT_SHARE`] free, or a table found no run), in `coarse_ms`; 0: never.
static SHORT_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A view heap is short of dynamic slots now ([`SHORT_AT`]).
fn slots_short_now() {
    // (Coarse: at most one store a millisecond from all threads.)
    let now = crate::host::coarse_ms().max(1);
    if SHORT_AT.load(std::sync::atomic::Ordering::Relaxed) != now {
        SHORT_AT.store(now, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether a view heap was short of dynamic slots in the last second: work
/// that would hold more slots at once waits for them then
/// (`VICTORY_JOIN_HELD`: a joined submission keeps every part's lists, and
/// their tables' slots, until the last part lands; at the title's loading
/// bursts that left draws without slots and dropped them, though most of
/// those were held by the landed lists waiting out `VICTORY_BURY_LAG`, a
/// joined flight counted as one entry until each part became one,
/// `crate::host`'s `held::Landed::of`).
pub(crate) fn slots_short() -> bool {
    let at = SHORT_AT.load(std::sync::atomic::Ordering::Relaxed);
    at != 0 && crate::host::coarse_ms().saturating_sub(at) < 1000
}

/// Since the last frame line ([`dyn_blocks`]): tables handed out of a
/// block, blocks taken, tables placed the old way with the switch on, slots
/// of blocks given back unused, times every block gave its slots back
/// before a table would have been refused; lists whose tables went back
/// under one take of the lock, and their tables.
pub(crate) static BLOCKS: [crate::striped::Striped; 7] = [const { crate::striped::Striped::new() }; 7];

/// Whether a list takes the dynamic slots of its tables a block at a time
/// and hands them out to its tables itself (`VICTORY_LIST_BLOCKS=1`; off by
/// default; with `VICTORY_AB` naming it, on and off while the title runs;
/// read at each table; `crate::draw::State::take_slots`). Not with thin
/// lists (`VICTORY_THIN`), whose recordings are closed elsewhere.
///
/// Every fresh table and one-view table took the heap's lock of its dynamic
/// slots ([`HostHeap::dynamic`]), shared by every recording thread, and gave
/// its slots back one by one as the list's submission ran; lists recorded
/// side by side interleaved their tables, and lists ran in another order
/// than they were recorded, so the free slots lay in pieces. With the switch
/// a list takes [`LIST_BLOCK`] slots under one take of the lock
/// ([`HostHeap::dynamic_block`]) while more than one slot in [`BLOCK_ROOM`]
/// is free, hands its tables out of them with no lock (the list's state is
/// its recording thread's), gives back the block's unused end when it is
/// closed, and the rest whole with its other slots, under the same rules as
/// before (its submission has run, it is reset or released). A table longer
/// than the block, or one when no block is to be had, is placed as before.
///
/// Unlike [`dyn_blocks`] (a block to each recording thread, its tables given
/// back one by one; +1.06 +- 0.50 ms of frame here), the block is the
/// list's: what a list takes goes back together. From voidopcode/vilocity
/// d52fdcb (voidopcode, 29 Nov, GPL-3.0; "each list takes its slots in
/// blocks, given back whole", `VILOCITY_TABLE_BLOCK`, 1024, on there): on an
/// RTX 5080 its night walk went from 111-999 refused tables and dropped draws
/// to 11-99 and none; vilocity's profile had lock waits at 21 % of its list
/// threads' samples (4315c77). Part 3's #16; written for this tree, without
/// vilocity's longest-run search (a block is taken whole or not at all).
pub(crate) fn list_blocks() -> bool {
    crate::asked!("VICTORY_LIST_BLOCKS") && !crate::list::thin::on()
}

/// Dynamic slots a list takes at once ([`list_blocks`]).
pub(crate) const LIST_BLOCK: u32 = 1024;

/// Since the last frame line ([`list_blocks`]): blocks taken, tables and
/// one-view tables handed out of a list's block, tables placed as before
/// (longer than a block, or no block to be had), slots of blocks given back
/// unused when their list was closed or took another.
pub(crate) static LIST_BLOCKS: [crate::striped::Striped; 4] = [const { crate::striped::Striped::new() }; 4];

/// For the frame-rate line (`split_line`), once lists took blocks.
#[cfg(feature = "diagnostics")]
pub(crate) fn list_blocks_line(frames: f64) {
    let [taken, handed, placed, tails] = std::array::from_fn(|i| LIST_BLOCKS[i].take() as f64 / frames);
    if !list_blocks() && taken + handed + placed + tails == 0.0 {
        return;
    }
    tracing::info!(
        "dynamic descriptor slots per frame (VICTORY_LIST_BLOCKS {}): {taken:.0} blocks of {LIST_BLOCK} taken by lists, \
         {handed:.0} tables handed out of a list's block (without the heap's lock), {placed:.0} placed as before (longer, or \
         no block to be had), {tails:.0} slots of blocks given back unused at their list's close",
        if list_blocks() { "on" } else { "off" }
    );
}

/// `n` slots out of `block` (`[first, end)`), if it has them: the first's
/// place.
fn hand_out(block: &mut (u32, u32), n: u32) -> Option<u32> {
    let (first, end) = *block;
    (end - first >= n).then(|| {
        block.0 += n;
        first
    })
}

/// For the frame-rate line (`split_line`), once blocks were used.
#[cfg(feature = "diagnostics")]
pub(crate) fn blocks_line(frames: f64) {
    let [handed, taken, old, tails, closed, lists, tables] = std::array::from_fn(|i| BLOCKS[i].take() as f64 / frames);
    if !dyn_blocks() && handed + taken + old + tails + closed + lists == 0.0 {
        return;
    }
    let idle: u32 = super::with_view_heap(|host| host.idle.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(0);
    tracing::info!(
        "dynamic descriptor slots per frame (VICTORY_DYN_BLOCKS {}): {handed:.0} tables handed out of a thread's block \
         (without the heap's lock), {taken:.0} blocks of {BLOCK} taken, {old:.0} tables placed the old way (longer than \
         {BLOCK_TABLE}, or no room for a block); {tails:.0} slots of blocks given back unused, {closed:.0} times every \
         block gave its slots back before a table would have been refused; {lists:.0} lists gave back {tables:.0} \
         tables under one take of the lock; {idle} slots in blocks of the largest heap now",
        if dyn_blocks() { "on" } else { "off" }
    );
}

impl HostHeap {
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Self> {
        let host = host()?;
        let kind = if sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        let make = |count: u32| -> windows::core::Result<ID3D12DescriptorHeap> {
            // SAFETY: plain heap creation.
            unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            }
        };
        // A view heap ends at the null slot shaders clamp view indices to
        // (`probe_view_limit`), whatever the title's own count: the title's
        // slots, then the dynamic ones, then null up to and with that slot.
        if !sampler {
            probe_view_limit();
        }
        let null = if sampler {
            0
        } else {
            victory_shader::emit::view_heap_limit()
        };
        let raw = if sampler { 0 } else { victory_shader::emit::raw_views() };
        let extra = if sampler { 0 } else { dynamic_slots(count, null) };
        let (heap, count, size) = if null == 0 {
            match make(count + extra) {
                Ok(heap) => (heap, count, count + extra),
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "no host descriptor heap");
                    return None;
                }
            }
        } else {
            let size = if raw == 0 { null + 1 } else { 2 * raw };
            let fitted = if count + extra <= null {
                count
            } else {
                // shortcut: descriptors past the host's limit are left out; a title that reaches
                // them needs remapping. They read the null slot instead.
                tracing::warn!(count, "host view heap capped at {size}; views past it read a null slot");
                null - extra
            };
            match make(size) {
                Ok(heap) => (heap, fitted, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, size, "no host view heap");
                    return None;
                }
            }
        };
        // SAFETY: a live heap.
        let (cpu, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        tracing::debug!(count, sampler, "host descriptor heap");
        // SAFETY: a live shader-visible heap.
        let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart().ptr };
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((
            gpu,
            u64::from(size) * u64::from(step),
            u64::from(step),
            sampler,
        ));
        let strides = (!sampler)
            .then(|| {
                let bytes = u64::from(victory_shader::emit::SLOT_STRIDES_COUNT) * 4;
                let (buffer, data) = host.upload_buffer(bytes)?;
                // SAFETY: the buffer's whole mapping; a live buffer.
                let gpu = unsafe {
                    std::ptr::write_bytes(data, 0, bytes as usize);
                    buffer.GetGPUVirtualAddress()
                };
                crate::host::name(&buffer, || "element strides by view heap slot".to_owned());
                Some((buffer, gpu, data as usize))
            })
            .flatten();
        let marks = std::sync::Arc::new(QueueMarks::new(if sampler { 0 } else { count as usize }));
        let h = HostHeap {
            buffer_ranges: Mutex::new((0, crate::draw::HeapSweep::new())),
            heap,
            cpu,
            step,
            count,
            dynamic: extra,
            sampler,
            raw,
            twins: (0..if raw == 0 { 0 } else { count + extra }).map(|_| std::sync::atomic::AtomicBool::new(false)).collect(),
            #[cfg(feature = "diagnostics")]
            written: (0..if sampler || !crate::book::on() { 0 } else { size })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            made: Made::new(count as usize),
            quick: (0..count).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            copied: Mutex::new(Vec::new()),
            waiting: Mutex::default(),
            away: Mutex::default(),
            kept: (0..count + extra).map(|_| Mutex::new(None)).collect(),
            next: Mutex::new((0, Taken::new(extra as usize))),
            free: std::sync::atomic::AtomicU32::new(extra),
            too_long: std::sync::atomic::AtomicU32::new(u32::MAX),
            blocks: (0..if sampler { 0 } else { BLOCK_STRIPES }).map(|_| Mutex::new((0, 0))).collect(),
            idle: std::sync::atomic::AtomicU32::new(0),
            strides,
            buffers: Slots::new(count as usize),
            changed: Slots::new(count as usize),
            textures: Mutex::new(TextureQueue::with_marks(marks.clone())),
            marks,
            tabled: (0..if sampler { 0 } else { count })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            placed: {
                let spans = std::sync::Arc::<Mutex<Spans>>::default();
                if !sampler {
                    PLACED_SPANS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(std::sync::Arc::downgrade(&spans));
                }
                spans
            },
            spanned: Slots::new((count + extra) as usize),
            far: far::Place::default(),
        };
        // A slot never written is undefined: shaders reading one (a slot
        // the title wrote in a way we do not know, or a table entry no
        // used-resource entry names) read a wild address. Every slot starts
        // null instead.
        let started = std::time::Instant::now();
        if let Err(e) = h.fill_null(kind, size) {
            tracing::warn!(error = %e, "host descriptor heap not made null");
        }
        tracing::debug!(ms = started.elapsed().as_millis(), "host descriptor heap made null");
        Some(h)
    }

    /// Makes the first `total` slots null: one null slot in a CPU-side heap,
    /// doubled by copies to a block, the block copied over the heap.
    fn fill_null(&self, kind: D3D12_DESCRIPTOR_HEAP_TYPE, total: u32) -> windows::core::Result<()> {
        const BLOCK: u32 = 1 << 16;
        let Some(host) = host() else { return Ok(()) };
        // SAFETY: plain heap creation and copies inside live heaps.
        unsafe {
            let block: ID3D12DescriptorHeap =
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: BLOCK,
                    ..Default::default()
                })?;
            let start = block.GetCPUDescriptorHandleForHeapStart();
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + (i * self.step) as usize,
            };
            // (The twins are null buffer views.)
            let ends = if self.raw == 0 { [total, total] } else { [self.raw.min(total), total] };
            let mut done = 0;
            for (twin, end) in ends.into_iter().enumerate() {
                if done == end {
                    continue;
                }
                if self.sampler {
                    null_sampler(start);
                } else if twin == 1 {
                    null_buffer_view(start);
                } else {
                    null_view(start);
                }
                let mut filled = 1;
                while filled < BLOCK {
                    let n = filled.min(BLOCK - filled);
                    host.device.CopyDescriptorsSimple(n, at(filled), start, kind);
                    filled += n;
                }
                while done < end {
                    let n = BLOCK.min(end - done);
                    host.device.CopyDescriptorsSimple(n, self.cpu(done), start, kind);
                    done += n;
                }
            }
        }
        Ok(())
    }

    /// A plain point sampler at slot `index`, for sampler slots without a
    /// view.
    fn null_sampler(&self, index: u32) {
        null_sampler(self.at(index));
        self.put(index);
    }
}

/// A plain point sampler at `at`.
fn null_sampler(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        ..Default::default()
    };
    // SAFETY: a slot of a sampler heap of ours.
    unsafe { host.device.CreateSampler(&desc, at) };
}

impl HostHeap {
    /// `n` consecutive free dynamic slots (view heaps only), taken until
    /// [`HostHeap::release`]: the first's index.
    pub(crate) fn dynamic(&self, n: u32) -> Option<u32> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicAsked, 1);
        let blocks = dyn_blocks();
        let mut found = if blocks && n <= BLOCK_TABLE && !self.blocks.is_empty() {
            self.out_of_block(n)
        } else {
            if blocks {
                BLOCKS[2].add(1);
            } else if self.idle.load(Relaxed) > 0 {
                // (Switched off while blocks hold slots: they go back.)
                self.close_blocks();
            }
            self.search(&mut self.next.lock().unwrap_or_else(|e| e.into_inner()), n)
        };
        // Before a table is refused, the slots the blocks hold that no table
        // took go back, and the search is made again: blocks never refuse a
        // table for want of slots they hold unused.
        if found.is_none() && self.idle.load(Relaxed) > 0 {
            self.close_blocks();
            BLOCKS[4].add(1);
            found = self.search(&mut self.next.lock().unwrap_or_else(|e| e.into_inner()), n);
        }
        let Some(first) = found else {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(n, "no free dynamic descriptor slots: a table is not made"));
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::DynamicRefused, 1);
                add(C::DynamicNs, started.elapsed().as_nanos() as u64);
            }
            return None;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicNs, started.elapsed().as_nanos() as u64);
        Some(self.count + first)
    }

    /// For a list's block ([`list_blocks`]): `want` free slots in a row
    /// (more than `n`), taken under one take of `next`'s lock, while more
    /// than one dynamic slot in [`BLOCK_ROOM`] is free; else `n` as
    /// [`HostHeap::dynamic`] takes them. The first's index, and how many were
    /// taken.
    pub(crate) fn dynamic_block(&self, n: u32, want: u32) -> Option<(u32, u32)> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.sampler && n > 0 && want > n && want <= self.dynamic && self.free.load(Relaxed) >= self.dynamic / BLOCK_ROOM {
            // (A search that finds no run of `want` notes it, as any does:
            // the search for `n` below still looks.)
            let found = self.search(&mut self.next.lock().unwrap_or_else(|e| e.into_inner()), want);
            if let Some(first) = found {
                LIST_BLOCKS[0].add(1);
                return Some((self.count + first, want));
            }
        }
        LIST_BLOCKS[2].add(1);
        self.dynamic(n).map(|first| (first, n))
    }

    /// Under `next`'s lock (`guard`): `n` free slots in a row, taken; the
    /// first's place among the dynamic slots.
    fn search(&self, guard: &mut (u32, Taken), n: u32) -> Option<u32> {
        let (next, taken) = guard;
        let enough = self.free.load(std::sync::atomic::Ordering::Relaxed) >= n
            && n < self.too_long.load(std::sync::atomic::Ordering::Relaxed);
        let n = n as usize;
        // Search from `next` on, then from the start (extending past cursor by
        // n - 1 so contiguous runs crossing the cursor are not missed).
        let cursor = *next as usize;
        let end = self.dynamic as usize;
        let second_end = cursor.saturating_add(n.saturating_sub(1)).min(end);
        // A run cannot wrap past the end: the two parts are searched apart,
        // a word of slots at a time ([`Taken`]).
        let found = if enough { taken.find(cursor, end, n).or_else(|| taken.find(0, second_end, n)) } else { None };
        let Some(first) = found else {
            if enough {
                self.too_long.fetch_min(n as u32, std::sync::atomic::Ordering::Relaxed);
            }
            if !self.sampler {
                slots_short_now();
            }
            return None;
        };
        taken.set(first, first + n, true);
        let left = self.free.fetch_sub(n as u32, std::sync::atomic::Ordering::Relaxed).saturating_sub(n as u32);
        if !self.sampler && left < self.dynamic / SHORT_SHARE {
            slots_short_now();
        }
        *next = ((first + n) % end) as u32;
        Some(first as u32)
    }

    /// [`HostHeap::dynamic`] with [`dyn_blocks`]: `n` slots (at most
    /// [`BLOCK_TABLE`]) out of this thread's block, without `next`'s lock.
    /// A block that has fewer left gives the rest back, and a new one of
    /// [`BLOCK`] is taken under the lock while more than one slot in
    /// [`BLOCK_ROOM`] is free; else the table is placed the old way, under
    /// the same take of the lock. The first's place among the dynamic slots.
    fn out_of_block(&self, n: u32) -> Option<u32> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut block = self.blocks[crate::striped::slot() % self.blocks.len()].lock().unwrap_or_else(|e| e.into_inner());
        if let Some(first) = hand_out(&mut block, n) {
            self.idle.fetch_sub(n, Relaxed);
            BLOCKS[0].add(1);
            return Some(first);
        }
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        self.give_tail(&mut guard, &mut block);
        if self.free.load(Relaxed) >= self.dynamic / BLOCK_ROOM
            && let Some(at) = self.search(&mut guard, BLOCK)
        {
            *block = (at, at + BLOCK);
            self.idle.fetch_add(BLOCK, Relaxed);
            BLOCKS[1].add(1);
            let first = hand_out(&mut block, n);
            self.idle.fetch_sub(n, Relaxed);
            BLOCKS[0].add(1);
            return first;
        }
        BLOCKS[2].add(1);
        self.search(&mut guard, n)
    }

    /// Under `next`'s lock (`guard`) and the block's: what `block` holds
    /// that no table took goes back; it is empty then.
    fn give_tail(&self, guard: &mut (u32, Taken), block: &mut (u32, u32)) {
        use std::sync::atomic::Ordering::Relaxed;
        let (first, end) = std::mem::take(block);
        if first < end {
            let given = guard.1.set(first as usize, end as usize, false) as u32;
            self.free.fetch_add(given, Relaxed);
            self.too_long.store(u32::MAX, Relaxed);
            self.idle.fetch_sub(end - first, Relaxed);
            BLOCKS[3].add(u64::from(end - first));
        }
    }

    /// Every block's slots that no table took go back (each block's lock,
    /// then `next`'s, the order [`HostHeap::out_of_block`] takes them in).
    fn close_blocks(&self) {
        for block in &self.blocks {
            let mut block = block.lock().unwrap_or_else(|e| e.into_inner());
            if block.0 < block.1 {
                let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
                self.give_tail(&mut guard, &mut block);
            }
        }
    }

    /// The title slots this heap has host slots for; fewer than the title's
    /// when the host caps its size.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    /// The dynamic slots free now, and how many the heap has (none in a
    /// sampler heap).
    pub(crate) fn dynamic_free(&self) -> (u32, u32) {
        (self.free.load(std::sync::atomic::Ordering::Relaxed), self.dynamic)
    }

    /// The GPU address of the table of element strides by title slot (view
    /// heaps).
    pub(crate) fn strides_gpu(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.1)
    }

    /// The table's buffer, for a list to hold.
    pub(crate) fn strides_buffer(&self) -> Option<&ID3D12Resource> {
        self.strides.as_ref().map(|s| &s.0)
    }

    /// Up to `max` title slots whose texture view is due at `frame`, each
    /// with its write number, in the order to serve them
    /// ([`TextureQueue::due`]), and the queue's counts
    /// ([`TextureQueue::census`]).
    pub(crate) fn texture_slots_due(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, [u64; 5]) {
        let (due, census) = self.textures.lock().unwrap_or_else(|e| e.into_inner()).due_and_census(frame);
        (if max == 0 { Vec::new() } else { due.order(max) }, census)
    }

    /// [`HostHeap::texture_slots_due`], and beside each slot what
    /// [`TextureQueue::checked`] said of it then, read in the same take of
    /// the lock (the pass asks it slot by slot, under the lock each time).
    pub(crate) fn texture_slots_due_known(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>, [u64; 5]) {
        let (due, census) = self.textures.lock().unwrap_or_else(|e| e.into_inner()).due_and_census(frame);
        let (order, known) = if max == 0 { (Vec::new(), Vec::new()) } else { due.ordered(max) };
        (order, known, census)
    }

    /// The write of the entry the queue holds for title slot `index`, by its
    /// marks (0: none; [`QueueMarks`], kept whatever [`queue_marks`] says),
    /// without its lock; `None`: not known so (ask the queue).
    pub(crate) fn texture_slot_write(&self, index: u32) -> Option<u64> {
        self.marks.get(index)
    }

    /// What the pass found of slots it took, each with the write it was
    /// handed, told under one take of the lock, as
    /// [`HostHeap::texture_slot_done`], `_recheck`, `_later` and `_held`
    /// tell it one at a time. Leaves `told` empty.
    pub(crate) fn texture_slots_told(&self, told: &mut Vec<(u32, u64, Told)>) {
        if told.is_empty() {
            return;
        }
        TOLD[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TOLD[1].fetch_add(told.len() as u64, std::sync::atomic::Ordering::Relaxed);
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        for (index, write, what) in told.drain(..) {
            textures.told(index, write, what);
        }
    }

    /// A number that changes when a slot is written or made due anew, and
    /// whether memory was noted since a pass last took the notes.
    pub(crate) fn texture_news(&self) -> (u64, bool) {
        let writes = self.textures.lock().unwrap_or_else(|e| e.into_inner()).writes;
        let noted = |ranges: &Mutex<Vec<(u64, u64)>>| !ranges.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        let requeued = || !AHEAD_REQUEUE.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        (writes, noted(&REMAPPED) || noted(&PAGE_WRITTEN) || requeued())
    }

    /// Every title slot of the queue that is due at `frame`, and whether
    /// it was uploaded before (in part, or whole and waiting for another
    /// look): for the card accounting line
    /// (`crate::resource::card_accounting`).
    pub(crate) fn texture_slots_all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        let textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        textures
            .slots
            .iter()
            .filter(|(_, w)| w.due <= frame)
            .map(|(&index, w)| (index, w.mapped > 0 || w.checked.2 != 0))
            .collect()
    }

    /// The texture view of title slot `index` (as handed out with `write`)
    /// was brought up to date: due again from frame `again` (uploaded with
    /// that many bytes of its memory there, not all), or not until the
    /// slot is written again.
    pub(crate) fn texture_slot_done(&self, index: u32, write: u64, again: Option<(u64, u64)>) {
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        match again {
            Some((frame, mapped)) => textures.partly(index, write, frame, mapped),
            None => textures.done(index, write),
        }
    }

    /// Title slot `index` was uploaded: see [`TextureQueue::recheck`].
    pub(crate) fn texture_slot_recheck(&self, index: u32, write: u64, due: u64, checked: Checked) {
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        textures.recheck(index, write, due, checked);
    }

    /// See [`TextureQueue::checked`].
    pub(crate) fn texture_slot_checked(&self, index: u32) -> Option<Checked> {
        self.textures.lock().unwrap_or_else(|e| e.into_inner()).checked(index)
    }

    /// Nothing to upload at title slot `index` now (its memory is not
    /// mapped, or no more of it than before): looked at again after 1, 2,
    /// 4, ... frames, at most `most`.
    pub(crate) fn texture_slot_later(&self, index: u32, write: u64, frame: u64, most: u64) {
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        textures.later(index, write, frame, most);
    }

    /// See [`TextureQueue::hold`].
    pub(crate) fn texture_slot_held(&self, index: u32, write: u64, due: u64) {
        self.textures.lock().unwrap_or_else(|e| e.into_inner()).hold(index, write, due);
    }

    /// See [`TextureQueue::room`].
    pub(crate) fn texture_slots_room(&self, frame: u64) -> usize {
        self.textures.lock().unwrap_or_else(|e| e.into_inner()).room(frame)
    }

    /// Bytes of title slot `index`'s memory that were mapped when it was
    /// last uploaded in part (0: not uploaded, or whole).
    pub(crate) fn texture_slot_mapped(&self, index: u32) -> u64 {
        self.textures.lock().unwrap_or_else(|e| e.into_inner()).mapped(index)
    }

    /// Takes the ranges of title memory the runtime mapped, unmapped or
    /// wrote since the last call ([`remapped`]) and makes the slots whose
    /// placed texture lies there due from the next frame (by when a write
    /// under way has landed): memory that arrived is uploaded, memory that
    /// went makes the slot null ([`HostHeap::texture_slot_gone`]), and a
    /// texture streamed into the place of another of the same description
    /// is uploaded although no descriptor says so. Slots tables read are
    /// left to their draws. Returns how many slots it made due.
    /// The slots of this heap whose upload ahead of the lists failed
    /// ([`AHEAD_REQUEUE`]) are made due now, if the title's record is as
    /// it was and no table read them lately (their draws upload them).
    /// shortcut: the ranges are kept in one place for all heaps; the heap
    /// whose pass runs first takes them (a title has one view heap).
    pub(crate) fn texture_slots_remapped(&self, frame: u64) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        self.texture_slots_page_written(frame);
        let requeued = self.texture_slots_requeued(frame);
        let mut ranges = std::mem::take(&mut *REMAPPED.lock().unwrap_or_else(|e| e.into_inner()));
        if ranges.is_empty() {
            return requeued;
        }
        join(&mut ranges);
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_in(start, end)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        STALE[3].fetch_add(slots.len() as u64, Relaxed);
        slots.len() + requeued
    }

    /// [`HostHeap::texture_slots_remapped`]'s part for [`AHEAD_REQUEUE`];
    /// how many slots it made due.
    fn texture_slots_requeued(&self, frame: u64) -> usize {
        let mine: Vec<(usize, u32, u64, u64)> = {
            let mut pending = AHEAD_REQUEUE.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_empty() {
                return 0;
            }
            let own = std::ptr::from_ref(self) as usize;
            let (mine, rest) = pending.drain(..).partition(|&(heap, ..)| heap == own);
            *pending = rest;
            mine
        };
        let due: Vec<u32> = mine
            .into_iter()
            .filter(|&(_, index, handle, key)| key != 0 && record_key(handle) == key && !self.tabled_lately(index, frame))
            .map(|(_, index, ..)| index)
            .collect();
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        for &index in &due {
            textures.changed(index, frame, frame);
        }
        due.len()
    }

    /// Makes the slots of the textures filled with less than was mapped
    /// ([`read_short`]) due from the next frame on. Returns how many.
    pub(crate) fn texture_slots_short(&self, frame: u64) -> usize {
        if self.sampler {
            return 0;
        }
        let starts = std::mem::take(&mut SHORT.lock().unwrap_or_else(|e| e.into_inner()).0);
        if starts.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        slots.len()
    }

    /// Takes the ranges of title memory written behind the guards' back
    /// since the last call ([`page_written`]) and finds the slots whose
    /// placed texture holds bytes of them ([`Spans::slots_holding`]). A
    /// slot whose texture was uploaded before the write shows the bytes
    /// from before: with `VICTORY_PAGE_WRITES` (`crate::watch::page_writes`,
    /// bit 2) it is due again [`PAGE_WRITE_AFTER`] frames on, as memory
    /// mapped under it would make it ([`HostHeap::texture_slots_remapped`]);
    /// its host copy exists, so the upload needs no room on the card. A
    /// slot still waiting for its first upload is left as it is: that
    /// upload takes the bytes that are there by then. Slots tables read
    /// are left to their draws. Counted either way; returns how many slots
    /// it made due.
    fn texture_slots_page_written(&self, frame: u64) -> usize {
        let ranges = std::mem::take(&mut *PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
        if ranges.is_empty() {
            return 0;
        }
        self.slots_written_under(&ranges, frame, crate::watch::page_writes() & 2 != 0)[2]
    }

    /// [`HostHeap::texture_slots_page_written`] for `ranges` (start, end):
    /// the slots that held bytes of them, those of them uploaded before,
    /// and those made due (the latter, if `due`).
    fn slots_written_under(&self, ranges: &[(u64, u64)], frame: u64, due: bool) -> [usize; 3] {
        use std::sync::atomic::Ordering::Relaxed;
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_holding(start, end)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        let held = slots.len();
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        // Uploaded before: out of the queue, or in it after an upload (in
        // part, or whole and being looked at again).
        slots.retain(|slot| textures.slots.get(slot).is_none_or(|w| w.mapped > 0 || w.checked.2 != 0));
        PAGE_WRITES[2].fetch_add(held as u64, Relaxed);
        PAGE_WRITES[3].fetch_add(slots.len() as u64, Relaxed);
        if !due {
            return [held, slots.len(), 0];
        }
        for &slot in &slots {
            textures.changed(slot, frame, frame + PAGE_WRITE_AFTER);
        }
        [held, slots.len(), slots.len()]
    }

    /// Whether host slot `index` is made from the very record the title
    /// has at `handle` now. Its host texture then exists (a slot keeps what
    /// it views), so bringing that texture up to date takes no memory of
    /// the card.
    pub(crate) fn texture_slot_made_from(&self, index: u32, handle: u64) -> bool {
        if index >= self.count {
            return false;
        }
        // SAFETY: the handle is a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = u64::from(generation) << 32 | u64::from(i);
        if tag != VIEW_TAG {
            return false;
        }
        // And the slot holds a host resource: a slot is also noted as made
        // from a view the host could not make (`make` gave nothing, the
        // slot is null and keeps nothing). The host copy of such a
        // texture is held by no slot, may have been let go, and would be
        // made anew here, with the card full.
        if key == 0 || self.made.get(index) != Some(key) {
            return false;
        }
        let _made = self.made.lock(index);
        self.made.get(index) == Some(key) && self.kept_in(index).is_some()
    }

    /// Levels on demand (`crate::tiles`): makes again the host slots of the
    /// placed textures whose first level with memory changed since the
    /// last call ([`levels_changed`]), each from the view it was made
    /// from, so that it shows the texture from that level ([`make`]). Only
    /// slots that are made; a slot draws read through a table is made by
    /// its draw. Returns how many it made.
    /// shortcut: the starts are kept in one place for all heaps; the heap
    /// whose pass runs first takes them (a title has one view heap).
    /// Levels on demand (`crate::tiles`): the card has room, so the slots
    /// of up to [`Self::WAITING_A_PASS`] placed textures whose upload left
    /// a held level without tiles at least a second ago
    /// ([`levels_waiting`]) are due again from the next frame, as memory
    /// mapped under them would make them
    /// ([`HostHeap::texture_slots_remapped`]): the upload then gives the
    /// level its tiles. To be called only while the card has room: without
    /// it the upload would give nothing again. Slots tables read are left
    /// to their draws (`texture.rs` `upload` asks again for those). Returns
    /// how many slots it made due.
    /// shortcut: kept in one place for all heaps, as the starts below.
    pub(crate) fn texture_slots_waiting(&self, frame: u64) -> usize {
        if self.sampler {
            return 0;
        }
        let starts: Vec<u64> = {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            if waiting.is_empty() {
                return 0;
            }
            let starts: Vec<u64> = waiting
                .iter()
                .filter(|&(_, &since)| crate::host::long_ago(since, 1000, 2))
                .map(|(&start, _)| start)
                .take(Self::WAITING_A_PASS)
                .collect();
            for start in &starts {
                waiting.remove(start);
            }
            starts
        };
        if starts.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        crate::tiles::STATS[10].fetch_add(slots.len() as u64, std::sync::atomic::Ordering::Relaxed);
        slots.len()
    }

    /// Textures a pass asks again for their levels
    /// ([`HostHeap::texture_slots_waiting`]): the first ones given tiles
    /// may take the room the others were asked for, and an upload that
    /// gives nothing is a whole texture staged and copied for nothing.
    const WAITING_A_PASS: usize = 128;

    pub(crate) fn texture_views_remade(&self) -> usize {
        if self.sampler {
            return 0;
        }
        {
            let mut after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
            if !after.is_empty() {
                let finished = crate::host::submissions().1;
                let mut now = RESHOWN.lock().unwrap_or_else(|e| e.into_inner());
                after.retain(|change| {
                    if change.after <= finished {
                        // (`VICTORY_SHOW_MAPPED`: the levels that upload
                        // found mapped are there now.)
                        if let Some((holds, mip)) = &change.mapped_mip {
                            holds.visible_mip.store(*mip, std::sync::atomic::Ordering::Relaxed);
                        }
                        now.push(change.start);
                    }
                    change.after > finished
                });
            }
        }
        let starts = std::mem::take(&mut *RESHOWN.lock().unwrap_or_else(|e| e.into_inner()));
        if starts.is_empty() {
            return 0;
        }
        let slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        let mut remade = 0;
        for slot in slots {
            let _made = self.made.lock(slot);
            let Some(key) = self.made.get(slot).filter(|&key| key != 0) else {
                continue;
            };
            let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                continue;
            };
            if let Some(kept) = make(&view, self.at(slot)) {
                self.put(slot);
                self.keep(slot, kept);
                remade += 1;
            }
        }
        remade
    }

    /// The memory of the texture title slot `index` views is not mapped
    /// (any more): a host slot made from it becomes null again, so that
    /// the host copy can be let go (`crate::resource::let_go_idle`; a slot
    /// keeps what it views). True if the slot was made.
    ///
    /// Not at the first look: a title that moves a texture in its streaming
    /// memory unmaps it before it maps it again, and what was shown went
    /// black for the pictures in between (session play-1125-0127: faces,
    /// books, posters and sleeves for 0.3 to 2 s). Only when it is still
    /// away `AWAY_MS` after it was first found away
    /// (`VICTORY_TEXTURE_AWAY_MS`; 0: at once, as before).
    pub(crate) fn texture_slot_gone(&self, index: u32) -> bool {
        const AWAY_MS: u64 = 3000;
        static WAIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let wait = *WAIT.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_AWAY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(AWAY_MS)
        });
        let _made = self.made.lock(index);
        let Some(key) = self.made.get(index).filter(|&key| key != 0) else {
            return false;
        };
        let now = crate::host::now_ms();
        {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            match away.get(&index) {
                Some(&(was, since)) if was == key && now.saturating_sub(since) < wait => return false,
                Some(&(was, _)) if was == key => {
                    away.remove(&index);
                }
                _ if wait == 0 => {}
                _ => {
                    away.insert(index, (key, now));
                    return false;
                }
            }
        }
        self.unmake(index);
        STALE[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// Whether host slot `index` shows the placed texture the title's record
    /// at `handle` views, by an earlier view of it.
    pub(crate) fn texture_slot_shows_other(&self, index: u32, handle: u64) -> bool {
        let key = record_key(handle);
        let Some(shown) = self.made.get(index) else {
            return false;
        };
        if key == 0 || shown == 0 || shown == key {
            return false;
        }
        let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
        matches!((view(shown), view(key)), (Some(a), Some(b)) if same_placed_texture(&a, &b))
    }

    /// Slot `index` is made from the record at `handle` (what it is now)
    /// when `list`, which holds the upload of what that view shows, has run:
    /// until then it shows what it showed. (Made at once, the frames on the
    /// card read the new view before its levels were filled.)
    pub(crate) fn texture_slot_flip(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        self.flip(list, index, handle, None);
    }

    /// The same of a slot that shows nothing of the texture the record at
    /// `handle` views, or something else: until then it shows the neutral
    /// texture ([`show_after`]).
    pub(crate) fn texture_slot_show_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if self.show_later(index, handle) {
            self.flip(list, index, handle, Some(crate::frame::current()));
        }
    }

    /// What slot `index` shows until the texture the record at `handle` views
    /// is shown. False: it shows it, or there is none.
    fn show_later(&self, index: u32, handle: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let key = record_key(handle);
        let view = view_at(key as u32, (key >> 32) as u32);
        let (true, Some(view)) = (key != 0, view) else {
            return false;
        };
        let stale = {
            let _made = self.made.lock(index);
            let Some(shown) = self.made.get(index) else {
                return false;
            };
            if shown == key {
                return false;
            }
            // (As `mirror`.)
            let stale = self.note_buffer(index, Some(&view), true);
            let old = view_at(shown as u32, (shown >> 32) as u32);
            let other = old.as_ref().map(|old| kin(old, &view));
            let kept = other.is_some_and(|kin| kin == Kin::Same || kin.kept(keep_shown()));
            if shown == 0 || !kept {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "neutral");
                self.quick_is(index, 0);
                self.made.set(index, 0);
                let kept = neutral_for(&view, self.at(index));
                self.put(index);
                self.clear_twin(index);
                LATE[3].fetch_add(u64::from(kept.is_some()), Relaxed);
                self.keep(index, kept);
            } else if matches!(other, Some(Kin::Moved | Kin::Other)) {
                // It goes on showing another texture: until a flip, which
                // may never come ([`HOLDING`]).
                self.hold(index, handle, key);
            }
            stale
        };
        self.unmake_stale(index, stale);
        true
    }

    /// [`HostHeap::texture_slot_show_after`] of a texture whose upload `job`
    /// makes: shown when that has run.
    pub(crate) fn texture_slot_show_ahead(&self, job: &crate::texture::ahead::Job, index: u32, handle: u64) {
        if !self.show_later(index, handle) {
            return;
        }
        let (heap, key) = (std::ptr::from_ref(self) as usize, record_key(handle));
        let late = Some(crate::frame::current());
        job.then(move || {
            let flip = Flip { after: 0, heap, index, handle, key, late };
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
        // Failed, or nothing to upload (`VICTORY_AHEAD_REQUEUE`): due again.
        job.on_fail(move || AHEAD_REQUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((heap, index, handle, key)));
    }

    /// [`HostHeap::mirror`] of a slot whose table a draw read: a texture made
    /// a moment ago is shown after the draw's list ([`show_after`]; the draw
    /// reads the table's dynamic slots).
    pub(crate) fn mirror_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if show_after()
            && index < self.count
            && !self.texture_slot_made_from(index, handle)
            && let Some(view) = super::view(handle)
            && let Some(View::Shader(resource, _)) = placed_texture(&view).or(Some(view))
            && crate::resource::buffer_bytes(resource as crate::object::This).is_none()
            && crate::resource::host_resource(resource as crate::object::This).is_some_and(crate::pool::fresh)
            && !crate::texture::ahead::there(resource as crate::object::This)
        {
            return self.texture_slot_show_after(list, index, handle);
        }
        self.mirror(index, handle, true);
    }

    fn flip(&self, list: &crate::host::HostList, index: u32, handle: u64, late: Option<u64>) {
        let (heap, key) = (std::ptr::from_ref(self) as usize, record_key(handle));
        list.defer_host(move || {
            let after = crate::host::submissions().0;
            let flip = Flip { after, heap, index, handle, key, late };
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    /// Makes the slots whose new view's upload has run
    /// ([`HostHeap::texture_slot_flip`]); returns how many.
    pub(crate) fn texture_slots_flip(&self) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        self.sweep_kept();
        let finished = crate::host::submissions().1;
        let ready: Vec<Flip> = {
            let mut flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if flips.is_empty() {
                return 0;
            }
            let own = std::ptr::from_ref(self) as usize;
            let (ready, wait): (Vec<Flip>, Vec<Flip>) =
                flips.drain(..).partition(|f| f.after <= finished && f.heap == own);
            *flips = wait;
            ready
        };
        let mut flipped = 0;
        for f in ready {
            let _made = self.made.lock(f.index);
            let Some(shown) = self.made.get(f.index) else {
                continue;
            };
            if shown == f.key {
                continue;
            }
            // Written again since, or made null: that write is in the queue.
            // (A slot shown late is null until now.)
            let view = view_at(f.key as u32, (f.key >> 32) as u32);
            let there = shown != 0 || f.late.is_some();
            let (true, true, Some(view)) = (f.key != 0 && record_key(f.handle) == f.key, there, view) else {
                FLIPPED[1].fetch_add(1, Relaxed);
                LATE[4].fetch_add(u64::from(f.late.is_some()), Relaxed);
                holding_lost(f.heap, f.index, f.key, "its record was written again or went");
                continue;
            };
            // Its memory went meanwhile: the texture pass finds that.
            if f.late.is_some()
                && let View::Placed(_, resource, desc) = &view
            {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    LATE[4].fetch_add(1, Relaxed);
                    holding_lost(f.heap, f.index, f.key, "its memory was unmapped by the swap");
                    continue;
                }
            }
            let made = make(&view, self.at(f.index));
            if made.is_none() {
                SWEPT[3].fetch_add(1, Relaxed);
                holding_lost(f.heap, f.index, f.key, "the host could not make its view at the swap");
            }
            if let Some(kept) = made {
                #[cfg(feature = "diagnostics")]
                note_before(f.index, shown, if f.late.is_some() { "shown after its upload" } else { "flip" });
                self.put(f.index);
                #[cfg(feature = "diagnostics")]
                let was = shown;
                self.quick_is(f.index, 0);
                self.made.set(f.index, f.key);
                self.keep(f.index, kept);
                #[cfg(feature = "diagnostics")]
                if f.late.is_some() && was != 0 {
                    same_bytes(was, f.key);
                }
                if let Some(since) = f.late {
                    let frames = crate::frame::current().saturating_sub(since);
                    let n = LATE[0].fetch_add(1, Relaxed) + 1;
                    let all = LATE[1].fetch_add(frames, Relaxed) + frames;
                    let most = LATE[2].fetch_max(frames, Relaxed).max(frames);
                    if n == 1 || n.is_multiple_of(5000) {
                        tracing::info!(
                            "slots shown after their texture's upload (VICTORY_SHOW_AFTER=1), since the start: {n}, {:.2} frames after they were asked for, the longest {most}; the neutral texture meanwhile in {}; {} not shown any more by then",
                            all as f64 / n as f64,
                            LATE[3].load(Relaxed),
                            LATE[4].load(Relaxed)
                        );
                    }
                } else {
                    flipped += 1;
                }
            }
        }
        FLIPPED[0].fetch_add(flipped as u64, Relaxed);
        flipped
    }

    /// Slot `index` goes on showing another texture than the one the
    /// record at `handle` (key `key`) views, until that one is made
    /// ([`HOLDING`]). Kept from the first time it was so.
    fn hold(&self, index: u32, handle: u64, key: u64) {
        let heap = std::ptr::from_ref(self) as usize;
        let since = crate::frame::current();
        let mut holding = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
        let entry = holding.entry((heap, index)).or_insert(Holding { handle, key, since, why: "no swap came" });
        if entry.key != key {
            *entry = Holding { handle, key, since, why: "no swap came" };
        }
    }

    /// The slots of this heap kept showing another texture ([`HOLDING`]):
    /// those whose swap came are let go; one still kept [`kept_sweep`]
    /// frames after it was asked for, with the title's record as it was, is
    /// a lost swap. It is made from its new view (the neutral texture if
    /// the host cannot make that), and its texture is due again so that the
    /// texture pass uploads what it holds. Once a frame.
    fn sweep_kept(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if LAST.swap(frame, Relaxed) == frame {
            return;
        }
        let heap = std::ptr::from_ref(self) as usize;
        let (frames, remake) = kept_sweep();
        // (Taken out under the map's lock, looked at under each slot's.)
        let mut lost = Vec::new();
        {
            let mut holding = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
            if holding.is_empty() {
                return;
            }
            holding.retain(|&(h, index), kept| {
                if h != heap {
                    return true;
                }
                // Swapped, showing nothing of another texture any more, or
                // written again (that write is in the queue).
                let shown = self.made.get(index);
                if shown == Some(kept.key) || shown == Some(0) || record_key(kept.handle) != kept.key {
                    return false;
                }
                if frame.saturating_sub(kept.since) < frames {
                    return true;
                }
                lost.push((index, kept.handle, kept.key, kept.since, kept.why));
                false
            });
        }
        let (mut due, mut again) = (Vec::new(), Vec::new());
        for (index, handle, key, since, why) in lost {
            let _made = self.made.lock(index);
            let Some(shown) = self.made.get(index) else {
                continue;
            };
            if shown == key || shown == 0 || record_key(handle) != key {
                continue;
            }
            let n = SWEPT[0].fetch_add(1, Relaxed) + 1;
            let view = view_at(key as u32, (key >> 32) as u32);
            if n <= 16 || n.is_power_of_two() {
                let shape = |key: u64| match view_at(key as u32, (key >> 32) as u32) {
                    Some(View::Placed(false, resource, desc)) => format!(
                        "{}x{} f{} at {:#x}",
                        resource[4],
                        resource[6],
                        resource[8],
                        u64::from(desc[10]) | u64::from(desc[11]) << 32
                    ),
                    Some(other) => format!("{other:?}").chars().take(80).collect(),
                    None => "nothing".into(),
                };
                tracing::warn!(
                    lost = n,
                    slot = index,
                    frames = frame.saturating_sub(since),
                    why,
                    shown = %shape(shown),
                    new = %shape(key),
                    remade = remake,
                    "a slot still showed the texture it showed before its new one: its swap was lost (VICTORY_KEPT_SWEEP)"
                );
            }
            if !remake {
                continue;
            }
            // Made from its new view only if that texture has its host copy:
            // none is made here (the card may have no room for it, which is
            // when the pass leaves such slots for later).
            let has_copy = |view: &View| match view {
                View::Placed(false, resource, desc) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    crate::resource::texture_at_made(address, resource)
                        .and_then(crate::resource::made_copy)
                        .is_some()
                }
                View::Shader(r, _) => crate::resource::made_copy(*r as crate::object::This).is_some(),
                _ => false,
            };
            if !view.as_ref().is_some_and(has_copy) {
                // Left as it is, due again, and looked at again later.
                SWEPT[2].fetch_add(1, Relaxed);
                again.push((index, handle, key, why));
                due.push(index);
                continue;
            }
            let made = view.as_ref().and_then(|view| make(view, self.at(index)));
            if let Some(kept) = made {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "swept");
                self.put(index);
                self.quick_is(index, 0);
                self.made.set(index, key);
                self.keep(index, kept);
                SWEPT[1].fetch_add(1, Relaxed);
            } else {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "swept, neutral");
                self.quick_is(index, 0);
                self.made.set(index, 0);
                let kept = match &view {
                    Some(view) => neutral_for(view, self.at(index)),
                    None => {
                        null_view(self.at(index));
                        None
                    }
                };
                self.put(index);
                self.clear_twin(index);
                self.keep(index, kept);
                SWEPT[4].fetch_add(1, Relaxed);
            }
            due.push(index);
        }
        if !again.is_empty() {
            let mut holding = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
            for (index, handle, key, why) in again {
                holding.entry((heap, index)).or_insert(Holding { handle, key, since: frame, why });
            }
        }
        for index in due {
            self.queue_texture(index, true, false, frame);
        }
    }

    /// The memory of the texture title slot `index` views is there (again):
    /// see [`HostHeap::texture_slot_gone`].
    pub(crate) fn texture_slot_here(&self, index: u32) {
        let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
        if !away.is_empty() {
            away.remove(&index);
        }
    }

    /// For `crate::resource::slot_evict` (`VICTORY_SLOT_EVICT=1`):
    /// every slot (title or dynamic) showing one of the host textures `raws`
    /// (raw pointers), as (index, raw, whether letting it go is safe, whether
    /// a draw's table showed it after frame `cutoff`). Safe: a title slot a
    /// draw read through a table lately, which that draw makes again by
    /// itself (`HostHeap::mirror_after`). Slots only shaders pick by index
    /// (nothing would make them again) and dynamic ones (a list not yet
    /// reset) are not. The second answer is the slot's table stamp
    /// ([`seen_since`]): a texture a draw reads through a table every frame
    /// never asks for its host copy again, so its last use says nothing of
    /// that.
    pub(crate) fn slots_showing(
        &self,
        raws: &std::collections::HashSet<usize>,
        frame: u64,
        cutoff: u64,
    ) -> Vec<(u32, usize, bool, bool)> {
        self.kept
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                // (A lock to a slot: see `kept`.)
                let raw = {
                    let r = slot.lock().unwrap_or_else(|e| e.into_inner());
                    windows::core::Interface::as_raw(r.as_ref()?.resource()) as usize
                };
                raws.contains(&raw).then(|| {
                    let i = i as u32;
                    let ok = i < self.count && !self.sampler && self.tabled_lately(i, frame);
                    (i, raw, ok, seen_since(self.tabled_stamp(i), cutoff, frame))
                })
            })
            .collect()
    }

    /// Title slot `index` goes back to null at once, its host copy about to
    /// be let go by `crate::resource::slot_evict`: as
    /// [`HostHeap::texture_slot_gone`] without its wait, for the copy is
    /// there and goes now. True if the slot was made.
    pub(crate) fn texture_slot_evicted(&self, index: u32) -> bool {
        let _made = self.made.lock(index);
        if self.made.get(index).is_none_or(|key| key == 0) {
            return false;
        }
        // (A wait of `texture_slot_gone` begun for this slot is over.)
        self.texture_slot_here(index);
        self.unmake(index);
        true
    }

    /// Makes host slot `index` null again, as it is before its view is
    /// made: a null view of the kind it held. Under its lock ([`Made`]).
    fn unmake(&self, index: u32) {
        self.quick_is(index, 0);
        let Some(key) = self.made.get(index) else {
            return;
        };
        self.made.set(index, 0);
        if key == 0 {
            return;
        }
        match view_at(key as u32, (key >> 32) as u32) {
            Some(view) => null_for(&view, self.at(index)),
            None => null_view(self.at(index)),
        }
        self.put(index);
        self.clear_twin(index);
        self.keep(index, None);
    }

    /// The slots [`HostHeap::note_buffer`] found stale for slot `index`, with
    /// what they were made from then, become null. None of their locks is
    /// held here; one made from another record meanwhile is left as it is.
    fn unmake_stale(&self, index: u32, stale: Vec<(u32, u64)>) {
        for (slot, key) in stale {
            if slot == index || key == 0 {
                continue;
            }
            let _made = self.made.lock(slot);
            if self.made.get(slot) == Some(key) {
                self.unmake(slot);
            }
        }
    }

    /// Title slot `index` is a table's ([`HostHeap::tabled`]). `read`: a
    /// draw read it through the table and brought what it views up to
    /// date, so the slot leaves the queue of textures picked by index; the
    /// caller makes the host slot in place ([`HostHeap::mirror`]), as the
    /// pass would have, for a shader that picks it by index all the same.
    pub(crate) fn texture_slot_tabled(&self, index: u32, read: bool) {
        self.tabled_in(index, read, crate::frame::current());
    }

    /// Whether the queue holds title slot `index`, by its marks
    /// ([`QueueMarks`]), without its lock; `None`: ask the queue (the marks
    /// are not used, or do not reach the slot).
    fn queued(&self, index: u32) -> Option<bool> {
        if !queue_marks() {
            return None;
        }
        self.marks.get(index).map(|write| write != 0)
    }

    /// [`HostHeap::texture_slot_tabled`] in frame `frame`.
    fn tabled_in(&self, index: u32, read: bool, frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(stamp) = self.tabled.get(index as usize) else {
            return;
        };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        let old = stamp.load(Relaxed);
        if !read {
            if old & !TABLED_READ != now {
                stamp.store(now, Relaxed);
            }
            return;
        }
        // Once per slot and frame: tables are read by every draw.
        if old != now | TABLED_READ {
            stamp.store(now | TABLED_READ, Relaxed);
            if tabled_out() {
                // Not in the queue: nothing to take out ([`queue_marks`], or
                // [`tabled_bits`] for this place alone).
                let queued = if tabled_bits() { self.marks.get(index).map(|write| write != 0) } else { self.queued(index) };
                if queued == Some(false) {
                    not_taken(0);
                    return;
                }
                let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
                if textures.take_out(index) {
                    TABLED_WRITES[1].fetch_add(1, Relaxed);
                }
            }
        }
    }

    /// Whether title slot `index` was a table's within the last
    /// [`TABLED_FRAMES`] frames before `frame` (never, if such slots are
    /// to be queued as any other).
    fn tabled_lately(&self, index: u32, frame: u64) -> bool {
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        tabled_out() && stamp != 0 && u64::from(now.wrapping_sub(stamp)) <= TABLED_FRAMES
    }

    /// What `tabled` holds for title slot `index`; 0: never a table's.
    fn tabled_stamp(&self, index: u32) -> u32 {
        self.tabled
            .get(index as usize)
            .map_or(0, |s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The queue's part of a write of title slot `index` in `frame`:
    /// `texture`, whether it now holds a view of a texture the title may
    /// fill; `seen` as for [`HostHeap::note_buffer`].
    fn queue_texture(&self, index: u32, texture: bool, seen: bool, frame: u64) {
        let stamp = if tabled_out() { self.tabled_stamp(index) } else { 0 };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        // A table's slot lately: the draw that reads it uploads its
        // texture, so its write waits for that draw.
        let lately = stamp != 0 && u64::from(now.wrapping_sub(stamp & !TABLED_READ)) <= TABLED_FRAMES;
        // Made now by a draw of this frame that read it through a table:
        // up to date.
        let read_now = seen && stamp == now | TABLED_READ;
        let keeps = texture && !read_now;
        // Nothing changes when a slot made (not written) is one the queue
        // holds: it stays as it is (`TextureQueue::written`); or when the slot
        // is to leave a queue that does not hold it ([`queue_marks`]; a write
        // always changes the queue).
        let unchanged_if_queued = match (keeps, seen) {
            (true, true) => Some(true),
            (true, false) => None,
            (false, _) => Some(false),
        };
        if unchanged_if_queued.is_some() && self.queued(index) == unchanged_if_queued {
            not_taken(1);
            return;
        }
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        if keeps {
            let due = if lately && !seen {
                TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                frame + TABLED_GRACE
            } else {
                0
            };
            textures.written(index, frame, due, seen);
        } else {
            textures.remove(index);
        }
    }

    /// Title slot `index` lies in a table a draw reads or had made afresh:
    /// what it holds is the draw's to make ([`HostHeap::copied_tabled`]).
    pub(crate) fn slot_tabled(&self, index: u32) {
        self.tabled_in(index, false, crate::frame::current());
    }

    /// The title slots that hold buffer views.
    pub(crate) fn buffer_slots(&self) -> Vec<u32> {
        self.buffers.all(|_| true)
    }

    /// Of [`HostHeap::buffer_slots`], those of one of `parts` parts: every
    /// slot is in the same part each time.
    pub(crate) fn buffer_slots_of(&self, part: u32, parts: u32) -> Vec<u32> {
        self.buffers.all(|slot| slot % parts == part)
    }

    /// [`HostHeap::mirror`] for the heap's buffer-view pass. With
    /// `VICTORY_HEAP_LOOK_QUIET=1` (off by default; also by `VICTORY_AB`)
    /// what it finds does not put the slot back in the written set, which
    /// had the next pass look at it again for nothing: a title write leaves
    /// a buffer slot for later, and the pass's own look made it again
    /// (upstream efc721780, through cxchhh: heap
    /// buffer passes took 7.4 ms there).
    pub(crate) fn mirror_for_pass(&self, index: u32, handle: u64) -> Option<View> {
        if !crate::asked!("VICTORY_HEAP_LOOK_QUIET") {
            return self.mirror(index, handle, true);
        }
        FOR_PASS.set(true);
        let view = self.mirror(index, handle, true);
        FOR_PASS.set(false);
        view
    }

    /// The title slots whose buffer view was written, or went, since the
    /// last call.
    pub(crate) fn buffer_changes(&self) -> Vec<u32> {
        self.changed.take()
    }

    /// Records what title slot `index` now holds for shaders that pick
    /// buffers from the heap: its element stride in the table, and whether
    /// it is a buffer view at all.
    /// `seen`: the slot was not written now, a draw or a pass made its
    /// host slot from what it held.
    /// Returns the title slots whose placed texture view the write made
    /// stale ([`Spans`]), each with the record its host slot is made from:
    /// out of the queue of textures already, their host slots are the
    /// caller's to make null when it has let go of its own slot's lock
    /// ([`HostHeap::unmake_stale`]).
    fn note_buffer(&self, index: u32, view: Option<&View>, seen: bool) -> Vec<(u32, u64)> {
        if self.sampler {
            return Vec::new();
        }
        // Measured for the texture side of the same gap (textures a shader
        // picks by a computed index are neither made, if placed, nor
        // uploaded): slots written with a placed texture view, and with a
        // view of a texture object.
        let texture = match view {
            Some(View::Placed(false, resource, _)) if resource[0] != 1 => {
                PLACED_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                true
            }
            Some(View::Shader(r, _)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
                OBJECT_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                true
            }
            _ => false,
        };
        self.queue_texture(index, texture, seen, crate::frame::current());
        // The memory a placed texture view describes. Not for a slot
        // tables read (thousands of writes a frame, each read by its
        // draw): no pass looks at it, and the same texture's view in a
        // slot shaders pick by index says what it says.
        let placed_view = match view {
            Some(View::Placed(false, resource, desc))
                if resource[0] != 1 && !self.tabled_lately(index, crate::frame::current()) =>
            {
                // (And the level the view starts at: word 4 of a texture
                // view's description, after format, dimension, mapping
                // and a pad.)
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let held = crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc));
                Some((resource, at, desc[4], held.map_or(u64::MAX, |held| at.saturating_add(held))))
            }
            _ => None,
        };
        // (Under the slot's lock, as every write of it: whether it is in
        // `spanned` changes only here.)
        let in_spans = |index: u32| {
            let bit = 1u64 << (index % 64);
            self.spanned.0.get(index as usize / 64).is_none_or(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
        };
        let stale = if placed_view.is_none() && !in_spans(index) && spans_quick() {
            SPANS_QUICK[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Vec::new()
        } else {
            use std::sync::atomic::Ordering::Relaxed;
            SPANS_QUICK[1].fetch_add(1, Relaxed);
            let mut placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            let span = placed_view.and_then(|(resource, start, first, held)| {
                Some((start, start.saturating_add(placed.bytes(resource)?), first, held))
            });
            match span {
                Some((start, end, first, held)) => {
                    SPANNED[0].fetch_min(start, Relaxed);
                    SPANNED[1].fetch_max(end, Relaxed);
                    placed.rule = stale_rule();
                    self.spanned.put(index);
                    let stale = placed.note(index, start, end, !seen);
                    placed.shows(index, first, held);
                    // (Under the lock of `placed`: a later write of one of
                    // them comes by here before it makes the slot.)
                    stale.into_iter().map(|slot| (slot, self.made.get(slot).unwrap_or(0))).collect()
                }
                None => {
                    placed.forget(index);
                    self.spanned.remove(index);
                    Vec::new()
                }
            }
        };
        if !stale.is_empty() {
            STALE[0].fetch_add(stale.len() as u64, std::sync::atomic::Ordering::Relaxed);
            // Only the ones the queue may hold ([`queue_marks`]).
            let queued: Vec<u32> = stale.iter().map(|&(slot, _)| slot).filter(|&slot| self.queued(slot) != Some(false)).collect();
            if queued.is_empty() {
                not_taken(2);
            } else {
                let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
                for slot in queued {
                    textures.remove(slot);
                }
            }
        }
        let stride = view.and_then(view_stride);
        let kind = view.map_or(0, view_kind);
        if let Some((_, _, data)) = &self.strides
            && index < victory_shader::emit::SLOT_STRIDES_COUNT
        {
            // LOCAL (port of fxceless #1216): constant buffer views marked;
            // programs read no other non-buffer slot as one.
            let entry = match (stride, view) {
                (Some(s), _) => s | kind,
                (None, Some(View::Constant(..))) if victory_shader::emit::constant_marks() => {
                    victory_shader::emit::SLOT_STRIDE_CONSTANT
                }
                _ => kind,
            };
            // SAFETY: inside the mapping; shaders read it while we write (a
            // dword, either value is one the slot had).
            unsafe { (*data as *mut u32).add(index as usize).write_volatile(entry) };
        }
        let was = if stride.is_some() {
            self.buffers.put(index);
            true
        } else {
            self.buffers.remove(index)
        };
        if was && !FOR_PASS.get() {
            self.changed.put(index);
        }
        stale
    }

    /// Gives back `n` dynamic slots from `first` (an index [`dynamic`]
    /// returned).
    ///
    /// [`dynamic`]: HostHeap::dynamic
    pub(crate) fn release(&self, first: u32, n: u32) {
        let Some(at) = first.checked_sub(self.count) else {
            return;
        };
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let end = (at + n).min(self.dynamic) as usize;
        if (at as usize) <= end {
            let given = guard.1.set(at as usize, end, false) as u32;
            self.free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
            self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// [`HostHeap::release`] of several tables (first, count) under one
    /// take of `next`'s lock ([`dyn_blocks`]): the same slots go back, and
    /// the counts change by the same.
    pub(crate) fn release_all(&self, tables: impl Iterator<Item = (u32, u32)>) {
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let (mut given, mut any) = (0u32, false);
        for (first, n) in tables {
            let Some(at) = first.checked_sub(self.count) else {
                continue;
            };
            let end = (at + n).min(self.dynamic) as usize;
            if (at as usize) <= end {
                given += guard.1.set(at as usize, end, false) as u32;
                any = true;
            }
        }
        if any {
            self.free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
            self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Makes slot `index` (a dynamic one) from `view`; a null view if the
    /// host cannot.
    pub(crate) fn make_at(&self, index: u32, view: &View) {
        let kept = make_twinned(view, self.at(index), self.twin(index));
        if kept.is_none() {
            null_for(view, self.at(index));
        }
        self.put(index);
        self.twin_made(index, kept.is_some() && twinned(view));
        self.keep(index, kept.flatten());
    }

    /// Makes slot `index` (a dynamic one) the view the record `words` names,
    /// from this thread's descriptor of it if the recording `recording` has
    /// made one, else as [`HostHeap::make_at`] does, and keeps that
    /// ([`ListViews`]). What is known of the record in this recording, and
    /// the view's place among the recording's (for [`listed_view`] and
    /// [`note_listed`]); `None` (the slot is not made): not a view kept so.
    /// With `hold` (the host list recording the draw, [`list_holds`]), that
    /// list holds what the view shows, and the slot holds nothing. And the
    /// view itself if `read` says, of what is known, that the caller reads
    /// it ([`read_once`]: else `None`, and [`listed_view`] gives it).
    pub(crate) fn make_listed(
        &self,
        recording: u64,
        words: [u32; 3],
        index: u32,
        hold: Option<&crate::host::HostList>,
        read: impl FnOnce(&Listed) -> bool,
    ) -> Option<(Listed, u32, Option<View>)> {
        // (A constant buffer view, which is never kept so, known by its
        // words before the map: `VICTORY_LISTED_CONSTANTS`.)
        if self.sampler || (super::names_constant(words) && listed_constants()) {
            return None;
        }
        let _listed = crate::slow_calls::part(crate::slow_calls::Part::Listed);
        // (`VICTORY_LISTED_PLACE`: the record looked up once.)
        let once = listed_place();
        LIST_VIEWS.with(|views| {
            let mut views = views.borrow_mut();
            let views = ListViews::of(&mut views, recording)?;
            let twins = self.twins.get(index as usize).is_some();
            // (`VICTORY_LISTED_HINT`: where it was last, if the view there is
            // of the record; the map only if not.)
            let hinted = hint::on();
            let found = if hinted {
                let made = &views.made;
                let look_up = || if once { made.get(&words).copied() } else { None };
                hint::place(&mut views.hints, &views.views, |v| v.words, words, look_up)
            } else if once {
                views.made.get(&words).copied()
            } else {
                None
            };
            let place = match found {
                Some(place) => place,
                None if once || !views.made.contains_key(&words) => {
                    let view = super::view_at(words[1], words[2])?;
                    // (As many as the map holds: the two are filled together.)
                    let place = views.views.len() as u32;
                    let at = 2 * place;
                    // (A constant buffer's bytes are copied for each draw.)
                    if at >= ListViews::SLOTS || matches!(view, View::Constant(..)) {
                        return None;
                    }
                    // (No twin where heaps hold none: it was made for every
                    // buffer view and never read, part 3's #6.)
                    let twin = twinned(&view) && TWINS_ON.load(std::sync::atomic::Ordering::Relaxed);
                    let (kept, _copied) = make_stamped(&view, words, views.slot(at), twin.then(|| views.slot(at + 1)))?;
                    let listed = Listed {
                        kind: crate::draw::view_kind(&view),
                        texture: is_texture_view(&view),
                        ready: (0, 0, false),
                        tabled: None,
                    };
                    views.made.insert(words, place);
                    views.views.push(ListView { words, view, at, twin, kept, listed });
                    if hinted {
                        views.hints.note(words, place);
                    }
                    #[cfg(feature = "diagnostics")]
                    if !_copied {
                        listed_made(words);
                    }
                    if once { place } else { views.made[&words] }
                }
                None => views.made[&words],
            };
            #[cfg(feature = "diagnostics")]
            LISTED[1].add(1);
            let made = &views.views[place as usize];
            let twin = made.twin && twins;
            // (`VICTORY_TABLE_COPY_ONE`: written with the table's others.)
            let pair = twin.then(|| (self.cpu(self.raw + index).ptr, views.slot(made.at + 1).ptr));
            if copies::gathered(self.step as usize, self.cpu(index).ptr, views.slot(made.at).ptr, pair) {
                self.note_written(index);
                if twin {
                    self.note_written(self.raw + index);
                }
            } else {
                self.copy_from(index, views.slot(made.at));
                if twin {
                    self.copy_from(self.raw + index, views.slot(made.at + 1));
                }
            }
            if twin {
                self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
            } else {
                self.clear_twin(index);
            }
            match hold {
                Some(list) => {
                    if let Some(kept) = &made.kept {
                        // (`VICTORY_KEEP_BY_LIST`: asked of the list once.)
                        if keep_by_list() {
                            keep_by(list, kept);
                        } else {
                            list.keep(kept);
                        }
                    }
                    self.keep(index, None);
                }
                None => self.keep_ref(index, made.kept.as_ref()),
            }
            let view = read(&made.listed).then(|| made.view.clone());
            Some((made.listed, place, view))
        })
    }

    /// As [`HostHeap::copy_to`], from the slot `from`, which the card does not
    /// see.
    fn copy_from(&self, to: u32, from: D3D12_CPU_DESCRIPTOR_HANDLE) {
        self.note_written(to);
        let Some(host) = host() else { return };
        // SAFETY: a slot of our heap, and one of this thread's heap.
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    }

    /// When slot `to` was written ([`HostHeap::written`]).
    fn note_written(&self, to: u32) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = to;
    }

    /// Makes slot `index` read nothing: a null view, or a plain sampler.
    pub(crate) fn make_null(&self, index: u32) {
        if self.sampler {
            self.null_sampler(index);
        } else if let Some(from) = null_made(NULL_PLAIN) {
            // (`VICTORY_NULL_COPY`: into the slot at once, not through this
            // thread's staging slot.)
            self.copy_from(index, from);
        } else {
            null_view(self.at(index));
            self.put(index);
        }
        self.clear_twin(index);
        self.keep(index, None);
    }

    /// Where the raw twin of slot `index` is made.
    fn twin(&self, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        (index < self.twins.len() as u32).then(|| staged(self.sampler, 1).unwrap_or_else(|| self.cpu(self.raw + index)))
    }

    /// The raw twin of slot `index` was made by this thread ([`make_twinned`]),
    /// or is a null view if it was not.
    fn twin_made(&self, index: u32, made: bool) {
        if !made {
            return self.clear_twin(index);
        }
        if let Some(shown) = self.twins.get(index as usize) {
            self.put_twin(index);
            shown.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The raw twin of slot `index` is a null view again.
    fn clear_twin(&self, index: u32) {
        if let Some(made) = self.twins.get(index as usize)
            && made.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            null_buffer_view(self.at(self.raw + index));
            self.put(self.raw + index);
        }
    }

    /// Slot `index` now views `resource` (or nothing of the host's).
    fn keep(&self, index: u32, resource: Option<ID3D12Resource>) {
        self.keep_slot(index, resource.map(SlotResource::Resource));
    }

    /// [`HostHeap::keep`] with what the slot holds as it is: a resource, or
    /// a buffer view's binding ([`bound_buffer_refresh`]). A binding is
    /// replaced even by one of the same resource: its range may be another
    /// (nightmarecatt/VIctory-NVIDIA ebb41c4d, 2571564f).
    fn keep_slot(&self, index: u32, resource: Option<SlotResource>) {
        use windows::core::Interface;
        let Some(slot) = self.kept.get(index as usize) else {
            return;
        };
        let new_raw = resource.as_ref().map(|new| new.resource().as_raw());
        let old = {
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            // The same again: nothing to retire.
            let same = match (slot.as_ref(), resource.as_ref()) {
                (None, None) => true,
                (Some(SlotResource::Resource(old)), Some(SlotResource::Resource(new))) => old.as_raw() == new.as_raw(),
                _ => false,
            };
            if same {
                return;
            }
            std::mem::replace(&mut *slot, resource)
        };
        // A running submission may still read the old resource through
        // this slot (not retired when the slot still views it).
        if let Some(old) = old
            && Some(old.resource().as_raw()) != new_raw
        {
            crate::host::retire_resource(old.into_resource());
        }
    }

    /// [`HostHeap::keep`] for a resource the caller holds: a reference is
    /// taken only if the slot does not view it already. The recording
    /// threads make slots again for every draw that views what they viewed,
    /// and each took and dropped a reference to the same resources as the
    /// others (an atomic on a line they all write).
    fn keep_ref(&self, index: u32, resource: Option<&ID3D12Resource>) {
        use windows::core::Interface;
        let Some(slot) = self.kept.get(index as usize) else {
            return;
        };
        let new_raw = resource.map(Interface::as_raw);
        let old = {
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            // The same again: nothing to take or retire. (A buffer binding
            // is replaced even by its own resource: its title range no
            // longer says what the slot views.)
            if same_plain(slot.as_ref(), resource) {
                return;
            }
            std::mem::replace(&mut *slot, resource.cloned().map(SlotResource::Resource))
        };
        // A running submission may still read the old resource through
        // this slot.
        if let Some(old) = old
            && Some(old.resource().as_raw()) != new_raw
        {
            crate::host::retire_resource(old.into_resource());
        }
    }

    /// What slot `index` views.
    fn kept_in(&self, index: u32) -> Option<ID3D12Resource> {
        let slot = self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner());
        Some(slot.as_ref()?.resource().clone())
    }

    /// The host copy and title range (address, bytes) title slot `index`
    /// was made from as a buffer view, if it was so made
    /// ([`bound_buffer_refresh`]) and still holds the record at `handle`.
    pub(crate) fn bound_buffer(&self, index: u32, handle: u64) -> Option<BufferBinding> {
        let _made = self.made.lock(index);
        let key = record_key(handle);
        if key == 0 || self.made.get(index) != Some(key) {
            return None;
        }
        let slot = self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref()? {
            SlotResource::Buffer(binding) => Some((**binding).clone()),
            SlotResource::Resource(_) => None,
        }
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view of `len` bytes
    /// of `buffer` from byte `offset` (a multiple of 16): a root SRV with a
    /// size, whose reads past it return zeros instead of reaching whatever
    /// the host placed after the buffer.
    pub(crate) fn raw_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let elements = (len / 4).clamp(1, u64::from(u32::MAX)) as u32;
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: offset / 4,
                    NumElements: elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device
                .CreateShaderResourceView(buffer, Some(&desc), self.at(index))
        };
        self.put(index);
        // (Bound by its handle, not read by index.)
        self.clear_twin(index);
        self.keep_ref(index, Some(buffer));
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view that reads
    /// zeros.
    pub(crate) fn null_raw_at(&self, index: u32) {
        null_buffer_view(self.at(index));
        self.put(index);
        self.clear_twin(index);
        self.keep(index, None);
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// `len` bytes of `buffer` from byte `offset` (a multiple of 16): a
    /// root UAV with a size, whose accesses past it do nothing instead of
    /// reaching whatever the host placed after the buffer.
    pub(crate) fn raw_uav_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let elements = (len / 4).clamp(1, u64::from(u32::MAX)) as u32;
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: offset / 4,
                    NumElements: elements,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device.CreateUnorderedAccessView(
                buffer,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.keep_ref(index, Some(buffer));
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// nothing: reads give zeros, writes are dropped.
    pub(crate) fn null_raw_uav_at(&self, index: u32) {
        let Some(host) = host() else { return };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        };
        // SAFETY: a slot of our heap; a null resource is allowed with a desc.
        unsafe {
            host.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.keep(index, None);
    }

    /// The shader-visible handle of slot `index`.
    pub(crate) fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live shader-visible heap.
        let start = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart().ptr };
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: start + u64::from(index) * u64::from(self.step),
        }
    }

    /// Makes slot `index` (a dynamic one) a constant buffer view of host
    /// memory, `size` bytes at `gpu` of `buffer`, which the slot holds.
    ///
    /// The list holds it too, until it is reset; the slot shows it until it
    /// is made again, and a shader that picks the slot by an index it
    /// computes from wrong data reads it through there. The list's scratch
    /// chunks go back to the pool and are freed past its limit: session n02
    /// lost the device to a page fault in the memory of three freed ones.
    /// `VICTORY_SLOT_HOLDS=0`: only the list holds it, as before.
    pub(crate) fn constant_at(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32) {
        static HOLDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let holds = *HOLDS.get_or_init(|| std::env::var_os("VICTORY_SLOT_HOLDS").is_none_or(|v| v != "0"));
        // (A raw view of them with `VICTORY_CBV_IN_PLACE`.)
        if cbv::on() {
            return self.raw_constant_at(index, buffer, gpu, size, holds);
        }
        let Some(host) = host() else { return };
        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: constant_bytes(size),
        };
        // A program that reads it as raw bytes reads its twin.
        let twin = self.twin(index).filter(|_| desc.SizeInBytes > 0);
        // (`VICTORY_CBV_COPY_ONE`: made in this thread's ring and copied with
        // the table's other descriptors, where views are made apart.)
        let gathered = twin.is_none()
            && copies::constants_on()
            && staged(self.sampler, 0).is_some()
            && copies::made_with_table(self.step as usize, self.cpu(index).ptr, |at| {
                // SAFETY: a slot of this thread's ring; the memory is the caller's.
                unsafe { host.device.CreateConstantBufferView(Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at }) };
            });
        if gathered {
            self.note_written(index);
        } else {
            // SAFETY: a slot of our heap; the memory is the caller's.
            unsafe {
                host.device
                    .CreateConstantBufferView(Some(&desc), self.at(index))
            };
            self.put(index);
        }
        if let Some(twin) = twin {
            // SAFETY: a live buffer that holds the range.
            let first = (gpu - unsafe { buffer.GetGPUVirtualAddress() }) / 4;
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first,
                        NumElements: desc.SizeInBytes / 4,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: as above, and a slot of our heaps.
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&raw), twin) };
        }
        self.twin_made(index, twin.is_some());
        // After the descriptor: what it showed is let go when nothing shows
        // it any more.
        self.keep_ref(index, holds.then_some(buffer));
    }

    /// Where a descriptor for slot `index` is made, then [`HostHeap::put`]:
    /// a slot of this thread's in a heap the card does not see
    /// ([`staged`]), or the slot itself.
    fn at(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        staged(self.sampler, 0).unwrap_or_else(|| self.cpu(index))
    }

    /// The descriptor this thread made last ([`HostHeap::at`]) goes to slot
    /// `index`.
    fn put(&self, index: u32) {
        self.copy_to(index, 0);
    }

    /// The raw twin this thread made last goes to that of slot `index`.
    fn put_twin(&self, index: u32) {
        if self.twin(index).is_some() {
            self.copy_to(self.raw + index, 1);
        }
    }

    fn copy_to(&self, to: u32, which: u32) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let (Some(from), Some(host)) = (staged(self.sampler, which), host()) else {
            return; // made in place
        };
        let kind = if self.sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        // SAFETY: a slot of our heap, and one of this thread's heap slots.
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, kind) };
    }

    fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + index as usize * self.step as usize,
        }
    }

    /// The records last seen of the title's heap, `step` bytes each, held for
    /// threads that compare what they read of its changed pages beside one
    /// another ([`Copied::changes`]; `super::sync_heaps`: the title copies
    /// records into its heap as bytes).
    ///
    /// The page says only that something on it was written, and `mirror`
    /// by itself would take every buffer or placed-texture record on it for
    /// newly written each time (it leaves such a slot unmade until a draw
    /// or a pass uses it): the texture queue's entry for the slot would
    /// start again, and the buffer pass would look at 2,048 slots for one
    /// that changed.
    pub(crate) fn copied_begin(&self, step: usize) -> Copied<'_> {
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        if copied.is_empty() {
            // Nothing there: a slot never looked at that holds nothing is
            // as it was.
            copied.resize(self.count as usize * step, 0);
        }
        let (at, len) = (copied.as_mut_ptr(), copied.len());
        Copied { at, len, step, _held: copied }
    }

    /// Whether new records of draws' tables are left to the draws
    /// (`VICTORY_HEAP_SYNC=all`: every new record is mirrored at once, as
    /// it first was).
    ///
    /// The title builds each draw's tables in its heap by copying records
    /// there as bytes: 60,000 to 210,000 a frame in its world (session
    /// play-1125-0127), 0.9 microseconds each on the submitting thread and
    /// 1.4 more in the buffer pass they were all handed to, 120 to 600 ms
    /// of every frame, and the draws make what they read of them anyway.
    pub(crate) fn copied_waits(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SYNC").is_none_or(|v| v != "all"))
    }

    /// Whether a draw read title slot `index` through a table within the
    /// last few frames before `frame` ([`HostHeap::tabled`]): what it holds
    /// is such a draw's to make.
    pub(crate) fn copied_tabled(&self, index: u32, frame: u64) -> bool {
        if !self.copied_waits() {
            return false;
        }
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        stamp != 0 && now.wrapping_sub(stamp) & !TABLED_READ <= COPIED_FRAMES
    }

    /// New records the title copied into slots `slots` in `frame` wait for
    /// the draw that may read them through a table.
    pub(crate) fn copied_wait(&self, frame: u64, slots: Vec<u32>) {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, slots));
    }

    /// The slots that have waited long enough at `frame`
    /// ([`HostHeap::copied_wait`]), each once.
    pub(crate) fn copied_before(&self, frame: u64) -> Vec<u32> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while waiting.front().is_some_and(|(written, _)| written + COPIED_GRACE <= frame) {
            out.extend(waiting.pop_front().into_iter().flat_map(|(_, slots)| slots));
        }
        drop(waiting);
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Makes host slot `index` from the record the title has at `handle`
    /// if it changed since, and returns the view recorded there. Buffer
    /// views are made only for draws (`for_draw`), which also copy their
    /// data: a host copy of a buffer is made on first use.
    pub(crate) fn mirror(&self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        if index >= self.count {
            // Diagnostic (NVIDIA heap cap): the highest title slot past the
            // host heap seen so far.
            static HIGHEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if HIGHEST.fetch_max(index, std::sync::atomic::Ordering::Relaxed) < index {
                tracing::warn!(
                    index,
                    count = self.count,
                    for_draw,
                    "title slot past the host heap"
                );
            }
            return None;
        }
        // SAFETY: the handle is a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        // Generations start at 1, so a made slot's key is never 0.
        let key = u64::from(generation) << 32 | u64::from(i);
        // Made from this record, and nothing has changed it: most of the
        // asks, from five recording threads, behind one lock while another
        // held it to make a descriptor (15 % of a recording thread's time in
        // the opening, profile cpu-1).
        if tag == VIEW_TAG
            && quick_mirror()
            && self.quick.get(index as usize).is_some_and(|k| k.load(std::sync::atomic::Ordering::Acquire) == key)
            && let Some(view) = view_at(i, generation)
        {
            return Some(view);
        }
        let held = self.made.lock(index);
        let shown = self.made.get(index).unwrap_or(0);
        let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten();
        let Some(view) = view else {
            // Not a view of ours (never written, or of a resource the
            // title released): nothing to read.
            if shown != 0 {
                self.quick_is(index, 0);
                self.made.set(index, 0);
                self.make_null(index);
                let _ = self.note_buffer(index, None, false);
            } else if for_draw {
                // Left for later and stale since: out of the sets and the stride table.
                let _ = self.note_buffer(index, None, false);
            }
            return None;
        };
        if shown != key {
            // Views of other textures in the memory this one describes
            // are stale: their host slots read nothing from here on, and
            // let go of the host copies they held.
            // (When this slot's lock is let go: a lock at a time.)
            let stale = self.note_buffer(index, Some(&view), for_draw);
            // A view of a texture object that has no host copy yet waits
            // for it, as buffer views wait for a draw: the slot is made
            // when the texture is first used (`super::make_waiting`), or
            // here when a draw reads the slot through a table.
            let waiting = if for_draw { None } else { view.waiting_texture() };
            if let Some(texture) = waiting {
                super::wait_for(texture, handle, matches!(view, View::Unordered(..)));
            }
            let later = !for_draw && (view.is_buffer() || waiting.is_some());
            // Another view of the placed texture the slot shows already (a
            // title that streams a texture in writes its view again with
            // more mips each time some arrive): the slot goes on showing
            // the old view until a draw or the texture pass makes the new
            // one and uploads what it shows. Made null here, the texture
            // read as nothing for as long as it waited in the queue, every
            // time it got sharper.
            if later
                && keep_views()
                && let Some(old) = view_at(shown as u32, (shown >> 32) as u32)
            {
                let kin = kin(&old, &view);
                if kin == Kin::Same {
                    KEPT_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some(view);
                }
                // And of another texture that can stand for it
                // ([`keep_shown`]): black, then grey for a frame or two is
                // what popped.
                if is_texture_view(&old) {
                    let kept = kin.kept(keep_shown());
                    rewritten(kin, kept);
                    if kept {
                        // Until the texture pass makes the new one, which
                        // may not be soon ([`HOLDING`]). (Not one of
                        // another size: the same texture streamed, whose
                        // smaller one may stand for it while the card is
                        // full.)
                        if matches!(kin, Kin::Moved | Kin::Other) {
                            self.hold(index, handle, key);
                        }
                        drop(held);
                        self.unmake_stale(index, stale);
                        return Some(view);
                    }
                }
            }
            #[cfg(feature = "diagnostics")]
            if !self.sampler && is_texture_view(&view) {
                note_before(index, shown, if later { "null, waits" } else { "at once" });
            }
            self.quick_is(index, 0);
            self.made.set(index, if later { 0 } else { key });
            let bound = !later && !self.sampler && bound_buffer_refresh();
            if bound {
                BOUND.with(|b| b.borrow_mut().take());
            }
            let kept = if later {
                None
            } else {
                make_twinned(&view, self.at(index), self.twin(index))
            };
            if kept.is_none() && !self.sampler {
                null_for(&view, self.at(index));
            }
            if kept.is_some() || !self.sampler {
                self.put(index);
            }
            self.twin_made(index, kept.is_some() && twinned(&view));
            // A buffer view's copy and range, as it was made from them
            // ([`bound_buffer_refresh`]); else the resource alone.
            let binding = if bound { BOUND.with(|b| b.borrow_mut().take()) } else { None };
            match binding {
                Some(binding) if kept.as_ref().is_some_and(Option::is_some) => {
                    self.keep_slot(index, Some(SlotResource::Buffer(Box::new(binding))));
                }
                _ => self.keep(index, kept.flatten()),
            }
            self.quick_is(index, if later { 0 } else { key });
            drop(held);
            self.unmake_stale(index, stale);
        }
        Some(view)
    }

    /// Whether slot `index` was made from no record: what [`HostHeap::mirror`]
    /// would find before it did nothing for one that holds no view.
    pub(crate) fn shows_none(&self, index: u32) -> bool {
        self.made.get(index).unwrap_or(0) == 0
    }

    /// Slot `index` is made from record `key` and stays so (0: not). Under
    /// the lock of `made`.
    fn quick_is(&self, index: u32, key: u64) {
        if let Some(quick) = self.quick.get(index as usize) {
            quick.store(key, std::sync::atomic::Ordering::Release);
        }
    }

    /// Whether slot `index` is backed by a made host descriptor, possibly
    /// from an older view of the title's (the full-card pass asks it before
    /// looking at a placed texture's memory: `draw::refused_before_looking`).
    pub(crate) fn made(&self, index: u32) -> bool {
        self.made.get(index).is_some_and(|key| key != 0)
    }

    /// Whether host slot `index` shows `buffer`; `None` if it shows no
    /// resource (diagnostics: a buffer view's slot must show the host copy
    /// that is brought up to date for it).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn shows(&self, index: u32, buffer: &ID3D12Resource) -> Option<bool> {
        let shown = self.kept_in(index)?;
        Some(windows::core::Interface::as_raw(&shown) == windows::core::Interface::as_raw(buffer))
    }

    /// What the queue of textures picked by index knows of title slot
    /// `index` at `frame`, in a few words (diagnostics).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn texture_slot_state(&self, index: u32, frame: u64) -> String {
        let textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        match textures.slots.get(&index) {
            None => "not queued".into(),
            Some(w) => format!(
                "queued due={} written@{} looks={} part_mapped={} recheck={}",
                if w.due <= frame { "now".to_string() } else { format!("@{}", w.due) },
                w.written,
                w.looks,
                w.mapped,
                w.checked.2 != 0
            ),
        }
    }

    /// The view host slot `index` was made from, in a few words, with the
    /// title and host addresses of a buffer view (diagnostics). "null" for
    /// a slot never made or left null.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_slot(&self, index: u32) -> Option<String> {
        let key = self.made.get(index)?;
        if key == 0 {
            return Some("null".into());
        }
        let view = view_at(key as u32, (key >> 32) as u32)?;
        let mut text: String = format!("{view:?}").chars().take(120).collect();
        if let Some((address, len)) = buffer_range(&view) {
            let host = crate::shadow::find(address, len.max(1)).map(|s| s.gpu(address));
            text.push_str(&format!(" title {address:#x}+{len:#x} host {host:#x?}"));
        }
        Some(text)
    }
}

/// Slots of this thread's own in heaps the card does not see, two of views
/// and two of samplers (`which` 0 or 1): descriptors are made there and
/// copied whole into the heaps it does see. Made in place they are seen half
/// written: an RX 7900 XTX saw a texture of no size in 4 % of its reads of
/// slots whose views a thread made over and over (the driver clears the
/// descriptor and fills it step by step), and none in 8,500 million with the
/// same descriptors copied, three times as fast
/// (`indirect::tests::descriptors_written_under_readers`). Title threads and
/// our passes rewrite slots while submissions run whose shaders pick them;
/// three device losses of 2026-11-25 (play-1125-0203, n02, n03) were reads of
/// memory no view names. `VICTORY_VIEW_COPY=0`: made in place, as before.
fn staged(sampler: bool, which: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    /// Threads at a time that have slots; more make views in place.
    const THREADS: u32 = 4096;
    struct Stage {
        starts: [usize; 2],
        steps: [usize; 2],
        _heaps: [ID3D12DescriptorHeap; 2],
    }
    // SAFETY: descriptor heaps are free-threaded; each thread has slots of
    // its own.
    unsafe impl Send for Stage {}
    // SAFETY: as above.
    unsafe impl Sync for Stage {}
    static STAGE: std::sync::OnceLock<Option<Stage>> = std::sync::OnceLock::new();
    /// Places given back, and how many were ever given out.
    static PLACES: Mutex<(Vec<u32>, u32)> = Mutex::new((Vec::new(), 0));
    struct Place(Option<u32>);
    impl Drop for Place {
        fn drop(&mut self) {
            if let Some(place) = self.0 {
                PLACES.lock().unwrap_or_else(|e| e.into_inner()).0.push(place);
            }
        }
    }
    thread_local! {
        static PLACE: Place = {
            let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
            Place(places.0.pop().or_else(|| {
                (places.1 < THREADS).then(|| {
                    places.1 += 1;
                    places.1 - 1
                })
            }))
        };
    }
    let stage = STAGE
        .get_or_init(|| {
            if std::env::var_os("VICTORY_VIEW_COPY").is_some_and(|v| v == "0") {
                return None;
            }
            let host = host()?;
            let make = |kind: D3D12_DESCRIPTOR_HEAP_TYPE| -> Option<ID3D12DescriptorHeap> {
                // SAFETY: plain heap creation.
                unsafe {
                    host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: 2 * THREADS,
                        ..Default::default()
                    })
                }
                .inspect_err(|e| tracing::warn!(error = %e, "no heap to make views in: they are made in place"))
                .ok()
            };
            let kinds = [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER];
            let heaps = [make(kinds[0])?, make(kinds[1])?];
            // SAFETY: live heaps, plain queries.
            let (starts, steps) = unsafe {
                (
                    [0, 1].map(|i: usize| heaps[i].GetCPUDescriptorHandleForHeapStart().ptr),
                    kinds.map(|kind| host.device.GetDescriptorHandleIncrementSize(kind) as usize),
                )
            };
            Some(Stage { starts, steps, _heaps: heaps })
        })
        .as_ref()?;
    // (A thread that is ending has none any more.)
    let place = PLACE.try_with(|p| p.0).ok().flatten()?;
    let kind = usize::from(sampler);
    Some(D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: stage.starts[kind] + (2 * place + which) as usize * stage.steps[kind],
    })
}

/// Logs `what` the first time it happens.
macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// A view description from its words, with the format as the host has it.
fn srv_desc(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

/// The unsigned integer format with the layout of a 16-bit float or
/// signed integer format (one, two or four channels), if `format` is one.
pub(crate) fn half_format(format: u32) -> Option<u32> {
    match format {
        // R16G16B16A16_FLOAT and _SINT: R16G16B16A16_UINT.
        10 | 14 => Some(12),
        // R16G16_FLOAT and _SINT: R16G16_UINT.
        34 | 38 => Some(36),
        // R16_FLOAT and _SINT: R16_UINT.
        54 | 59 => Some(57),
        _ => None,
    }
}

/// `view` as a shader is shown it where it moves a buffer's 16-bit
/// channels as unsigned integers
/// (`victory_shader::emit::HostShader::half_views`): a buffer view in a
/// 16-bit float or signed format, in the unsigned format of the same
/// layout, through which every 16-bit pattern is read and stored as it
/// is. `None` for every other view: the title's own serves (an unsigned
/// one already carries the bits; a texture can only be viewed in the
/// formats it was made for).
pub(crate) fn half_view(view: &View) -> Option<View> {
    // Buffer views: dimension 1 in the title's description of either kind.
    const BUFFER: u32 = 1;
    match view {
        View::Shader(resource, Some(desc)) if desc[1] == BUFFER => {
            let mut desc = *desc;
            desc[0] = half_format(desc[0])?;
            Some(View::Shader(*resource, Some(desc)))
        }
        View::Unordered(resource, counter, Some(desc)) if desc[1] == BUFFER => {
            let mut desc = *desc;
            desc[0] = half_format(desc[0])?;
            Some(View::Unordered(*resource, *counter, Some(desc)))
        }
        View::Placed(unordered, resource, desc) if resource[0] == BUFFER && desc[1] == BUFFER => {
            let mut desc = *desc;
            desc[0] = half_format(desc[0])?;
            Some(View::Placed(*unordered, *resource, desc))
        }
        _ => None,
    }
}

/// The format of `view`, a buffer view through which a shader moves
/// 16-bit channels as unsigned integers
/// (`victory_shader::emit::HostShader::half_views`), if those integers
/// are not what the console gives: a format of wider channels, a
/// normalised one or a signed 8-bit one, whose values the console converts
/// to and from halves. `None` for the formats the integers serve exactly
/// (16 bits a channel of any kind, through [`half_view`] where needed, and
/// unsigned channels of fewer bits; the title's are 16-bit unsigned) and
/// for any other view.
pub(crate) fn half_inexact(view: &View) -> Option<u32> {
    // Buffer views: dimension 1 in the title's description of either kind.
    const BUFFER: u32 = 1;
    // R16G16B16A16, R16G16 and R16 (float, unsigned, signed), then
    // R10G10B10A2, R8G8B8A8, R8G8 and R8 unsigned.
    const EXACT: [u32; 13] = [10, 12, 14, 34, 36, 38, 54, 57, 59, 25, 30, 50, 62];
    let format = match view {
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) if desc[1] == BUFFER => {
            desc[0]
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER && desc[1] == BUFFER => desc[0],
        _ => return None,
    };
    (!EXACT.contains(&format)).then_some(format)
}

fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

/// A buffer view of title memory at `address` on its host copy: the first
/// element moves by the copy's offset.
/// Bytes per element of a buffer view.
fn element_size(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> u64 {
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// The title memory a buffer shader or unordered access view reads: its
/// address and length.
pub(crate) fn buffer_range(view: &View) -> Option<(u64, u64)> {
    let (base, words): (u64, &[u32; 10]) = match view {
        View::Shader(r, Some(desc)) => (
            crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64,
            desc,
        ),
        View::Placed(false, resource, desc) if resource[0] == 1 => (
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            desc[..10].try_into().ok()?,
        ),
        View::Unordered(r, _, Some(desc)) => {
            let base = crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64;
            return unordered_range(base, desc);
        }
        View::Placed(true, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            return unordered_range(base, desc[..10].try_into().ok()?);
        }
        _ => return None,
    };
    let desc = srv_desc(words);
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The address a shader finds in a descriptor of title memory: where a
/// buffer view starts, or the ray-tracing structure of a structure's view
/// (no resource: the view's description holds the address, and the shader
/// walks the structure from there itself).
pub(crate) fn view_address(view: &View) -> Option<u64> {
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    match view {
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => {
            Some(u64::from(desc[4]) | u64::from(desc[5]) << 32)
        }
        _ => buffer_range(view).map(|range| range.0),
    }
}

/// The title memory the host slot of buffer view `view` is made on
/// (address, bytes): the whole buffer the view is of, which is what
/// [`make`] finds the host copy by. [`buffer_range`] is the part of it the
/// view reads.
pub(crate) fn buffer_extent(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Shader(r, Some(_)) | View::Unordered(r, _, Some(_)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        View::Placed(_, resource, desc) if resource[0] == 1 => Some((
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            u64::from(resource[4]) | u64::from(resource[5]) << 32,
        )),
        _ => None,
    }
}

/// Whether a buffer view is brought up to date in the host copy its slot
/// shows ([`buffer_copy`]). On by default; `VICTORY_VIEW_EXTENT=0` looks the
/// copy up by the view's range alone, as before.
fn view_extent() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_EXTENT").is_none_or(|v| v != "0"))
}

/// The host copy buffer view `view` reads, and the title range (address,
/// bytes) it reads there; `None` for other views and empty ranges.
///
/// The copy is the one the view's slot shows: [`make`] finds it by the
/// whole buffer the view is of ([`buffer_extent`]). Looked up by the range
/// the view reads, as it was, the copy is another one wherever the two
/// lookups differ: for memory outside buffer objects, a view of a part of a
/// buffer that crosses a window line (the buffer's window is two cells, the
/// part's one), and for buffer objects, a part that also lies in a smaller
/// buffer object. The slot then showed a copy nothing brought up to date,
/// and what shaders wrote through it was looked for in the other copy.
pub(crate) fn buffer_copy(view: &View) -> Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> {
    let (address, len) = buffer_range(view)?;
    if len == 0 {
        return None;
    }
    if view_extent()
        && let Some((base, width)) = buffer_extent(view)
        // (The console is lax: a view may begin past its buffer's end.)
        && address >= base
        && address - base < width.max(1)
        && let Some(shadow) = crate::shadow::find(base, width)
    {
        return Some((view_home(shadow, address, len, view_elements(view)?), address, len));
    }
    let shadow = crate::shadow::find(address, len)?;
    Some((view_home(shadow, address, len, view_elements(view)?), address, len))
}

/// [`buffer_range`] of an unordered access view of memory at `base`.
fn unordered_range(base: u64, words: &[u32; 10]) -> Option<(u64, u64)> {
    let desc = uav_desc(words);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32)?.0
    };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The host resource a slot made by [`make`] views, if any.
type Kept = Option<ID3D12Resource>;

/// The host copy and the title range (address, bytes) a buffer view was
/// made from ([`bound_buffer_refresh`]).
pub(crate) type BufferBinding = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

/// What a slot holds alive ([`HostHeap::keep`]): the resource it views,
/// or, for a buffer view with [`bound_buffer_refresh`], the copy and range
/// it was made from (which hold the copy's buffer).
enum SlotResource {
    Resource(ID3D12Resource),
    Buffer(Box<BufferBinding>),
}

impl SlotResource {
    /// The host resource the slot views.
    fn resource(&self) -> &ID3D12Resource {
        match self {
            Self::Resource(resource) => resource,
            Self::Buffer(binding) => &binding.0.buffer,
        }
    }

    /// [`SlotResource::resource`], taken.
    fn into_resource(self) -> ID3D12Resource {
        match self {
            Self::Resource(resource) => resource,
            Self::Buffer(binding) => binding.0.buffer.clone(),
        }
    }
}

/// Whether a slot that holds `slot` holds plain `new` already (a buffer
/// binding never counts as the same: [`HostHeap::keep_ref`]).
fn same_plain(slot: Option<&SlotResource>, new: Option<&ID3D12Resource>) -> bool {
    use windows::core::Interface;
    match (slot, new) {
        (None, None) => true,
        (Some(SlotResource::Resource(old)), Some(new)) => old.as_raw() == new.as_raw(),
        _ => false,
    }
}

/// Whether a title buffer slot keeps the copy and range it was made from,
/// and the heap's buffer pass brings that very copy up to date
/// (`VICTORY_BOUND_BUFFER_REFRESH=1`; off by default, as in the source).
/// Without it the pass finds the copy again from the view
/// ([`buffer_copy`]), which may be another one than the slot shows when
/// the copies changed since the slot was made: the one shown then kept old
/// bytes. Ported from nightmarecatt/VIctory-NVIDIA ebb41c4d and the slot
/// part of 2571564f (a fork of trustno1-coder/VIctory-NVIDIA).
pub(crate) fn bound_buffer_refresh() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BOUND_BUFFER_REFRESH"))
}

thread_local! {
    /// The binding [`buffer_srv`] or [`buffer_uav`] made last on this
    /// thread, for the slot being made ([`bound_buffer_refresh`]).
    static BOUND: std::cell::RefCell<Option<BufferBinding>> = const { std::cell::RefCell::new(None) };
}

/// A buffer view of title range `[start, start + bytes)` was made on copy
/// `shadow`: noted for the slot being made, with [`bound_buffer_refresh`].
fn note_bound(shadow: &std::sync::Arc<crate::shadow::Shadow>, start: u64, bytes: u64) {
    if bound_buffer_refresh() {
        BOUND.with(|b| *b.borrow_mut() = Some((shadow.clone(), start, bytes)));
    }
}

/// A structured buffer view (`first`, `count` elements of `stride` bytes,
/// `offset` bytes into its host copy) as a raw view of the same bytes:
/// its first dword and its dwords. Translated shaders read untyped buffers
/// as raw bytes at `element * stride + offset` (the stride from the
/// used-resource entry, or from the table by heap slot for a buffer picked
/// by index), and a raw read through a structured view gives zeros on
/// NVIDIA (reported upstream with PR #193; structured reads through raw
/// views were right there). So the host's view is raw whenever it can be:
/// the bytes must start on 16 (the host's raw view alignment) and be whole
/// dwords. A view that cannot stays structured.
fn raw_window(offset: u64, first: u64, count: u32, stride: u32) -> Option<(u64, u32)> {
    if stride == 0 {
        return None;
    }
    let start = first.checked_mul(u64::from(stride))?.checked_add(offset)?;
    let bytes = u64::from(count) * u64::from(stride);
    (start % 16 == 0 && bytes % 4 == 0)
        .then(|| u32::try_from(bytes / 4).ok().map(|dwords| (start / 4, dwords)))
        .flatten()
}

/// Whether the host accepts a buffer view with these fields of a buffer of
/// `width` bytes. It removes the device for one it does not (view creation
/// returns nothing), and the console is laxer: the title's heap holds
/// views past their memory's end, of no elements, of typeless formats
/// without the raw flag, with strides the host has no structured buffers
/// for. Since every buffer view of the heap is made for shaders that pick
/// them by index, one such view ended the run (2026-11-24, run 10).
fn buffer_view_ok(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> bool {
    use crate::resource::family;
    let f = format.0 as u32;
    let element = if raw {
        // raw: R32 typeless, counted in dwords, starting on 16 bytes
        if format != DXGI_FORMAT_R32_TYPELESS || stride != 0 || !first.is_multiple_of(4) {
            return false;
        }
        4
    } else if stride > 0 {
        // structured: no format, a stride the host takes
        if format != DXGI_FORMAT_UNKNOWN || stride > 2048 || !stride.is_multiple_of(4) {
            return false;
        }
        u64::from(stride)
    } else {
        // typed: a format with a size that is not typeless
        let typeless = family(f) == f && family(f + 1) == f;
        match crate::resource::element(f) {
            Some((bytes, 1)) if f != 0 && !typeless && bytes > 0 => bytes,
            _ => return false,
        }
    };
    count > 0
        && first
            .checked_add(u64::from(count))
            .and_then(|end| end.checked_mul(element))
            .is_some_and(|end| end <= width)
}

/// Raw twins ([`raw_twins`]) made since the last frame line, and those of them that
/// do not begin on 16 bytes, as a raw view must ([`move_raw`]), and those of
/// these that could not be moved there (null).
pub(crate) static TWINS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Moves the raw view at `at`, a slot of our heaps the card does not see,
/// which shows `bytes` from `start` on (GPU address), `by` bytes on: for a
/// twin whose view begins between two multiples of 16, where the host makes
/// no raw view. An AMD descriptor of a raw buffer is its address (48 bits),
/// its bytes and flags; only one that says just that is changed, and only
/// where what the handle points at is the descriptor. False: not moved.
pub(crate) fn move_raw(at: D3D12_CPU_DESCRIPTOR_HANDLE, start: u64, bytes: u32, by: u32) -> bool {
    // (Off dwords too, as the typed view it stands for begins there: a view
    // of 16 bit values at an odd one.)
    if by >= bytes {
        return false;
    }
    let mut words = [0u8; 16];
    if !crate::host::read_into(at.ptr as *const u8, &mut words) {
        return false;
    }
    let word = |i: usize| u32::from_le_bytes([words[4 * i], words[4 * i + 1], words[4 * i + 2], words[4 * i + 3]]);
    let address = u64::from(word(0)) | u64::from(word(1)) << 32;
    if address != start || word(2) != bytes || start >> 48 != 0 {
        return false;
    }
    let moved = start + u64::from(by);
    // SAFETY: this thread's own slot (it has slots of its own: the caller
    // asks only for those), read just now.
    unsafe {
        let words = at.ptr as *mut u32;
        words.write(moved as u32);
        words.add(1).write((moved >> 32) as u32);
        words.add(2).write(bytes - by);
    }
    true
}

/// The bytes a buffer view the host takes ([`buffer_view_ok`]) shows as a raw
/// view (first dword, dwords, and the bytes past that dword it begins: a raw
/// view begins on 16 bytes); of a buffer of `width` bytes.
fn twin_window(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> Option<(u64, u32, u32)> {
    use std::sync::atomic::Ordering::Relaxed;
    TWINS[0].fetch_add(1, Relaxed);
    let element = if raw {
        4
    } else if stride > 0 {
        u64::from(stride)
    } else {
        crate::resource::element(format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let (start, end) = (first * element, ((first + u64::from(count)) * element).next_multiple_of(4));
    let end = end.min(width & !3);
    let from = start & !15;
    if end <= start {
        return None;
    }
    let dwords = u32::try_from((end - from) / 4).ok()?;
    if from != start {
        TWINS[1].fetch_add(1, Relaxed);
    }
    Some((from / 4, dwords, (start - from) as u32))
}

/// The host copy a buffer view is found on, and the one it is made on.
type Copies = (std::sync::Arc<crate::shadow::Shadow>, std::sync::Arc<crate::shadow::Shadow>);

/// The host copy [`buffer_srv`] finds for the view `desc` of title memory
/// at `address` (`len` bytes), and the one it makes the view on
/// ([`view_home`]); their ids are noted in [`MADE_ON`].
fn srv_copies(address: u64, len: u64, desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> Option<Copies> {
    let shadow = crate::shadow::find(address, len)?;
    let unit = element_size(desc);
    // SAFETY: a buffer view's union member.
    let own = unsafe { desc.Anonymous.Buffer };
    let start = address + own.FirstElement * unit;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let home = view_home(shadow.clone(), start, u64::from(own.NumElements) * unit, kind);
    MADE_ON.set(Some((shadow.id(), home.id())));
    Some((shadow, home))
}

/// The bytes of an element of the unordered buffer view `desc` as
/// [`buffer_uav`] counts its first one (0: not known).
fn uav_unit(desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> u64 {
    // SAFETY: a buffer view's union member.
    let b = unsafe { desc.Anonymous.Buffer };
    if b.StructureByteStride > 0 {
        u64::from(b.StructureByteStride)
    } else if b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// [`srv_copies`] for [`buffer_uav`].
fn uav_copies(address: u64, len: u64, desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> Option<Copies> {
    let shadow = crate::shadow::find(address, len)?;
    let unit = uav_unit(desc);
    // SAFETY: a buffer view's union member.
    let own = unsafe { desc.Anonymous.Buffer };
    let start = address + own.FirstElement * unit;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let home = view_home(shadow.clone(), start, u64::from(own.NumElements) * unit, kind);
    MADE_ON.set(Some((shadow.id(), home.id())));
    Some((shadow, home))
}

fn buffer_srv(
    address: u64,
    len: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let (mut shadow, home) = srv_copies(address, len, &desc)?;
    let mut offset = shadow.offset(address);
    // The title range it views ([`bound_buffer_refresh`]).
    let bound = {
        let unit = element_size(&desc);
        // SAFETY: a buffer view's union member.
        let own = unsafe { desc.Anonymous.Buffer };
        (address + own.FirstElement * unit, u64::from(own.NumElements) * unit)
    };
    // SAFETY: a buffer view's union member.
    let own = unsafe { &mut desc.Anonymous.Buffer };
    if !std::sync::Arc::ptr_eq(&home, &shadow) {
        // Its own bytes: it begins where they do.
        (shadow, offset) = (home, 0);
        own.FirstElement = 0;
    }
    // A structured view as a raw view of the same bytes (see `raw_window`).
    // SAFETY: a buffer view's union member.
    let structured = unsafe { desc.Anonymous.Buffer };
    let window = (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, structured.FirstElement, structured.NumElements, structured.StructureByteStride))
        .flatten();
    if let Some((first, count)) = window {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
        desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: first,
            NumElements: count,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
    }
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    if window.is_none() {
        if element == 0 || offset % element != 0 {
            once!(
                offset,
                element,
                "buffer view not on an element of its host copy"
            );
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let width = shadow.width();
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "buffer view the host would refuse left null"
        );
        return None;
    }
    // The console has no component mapping; one the host does not know is the default's.
    if desc.Shader4ComponentMapping != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING {
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    let host = host()?;
    // (`VICTORY_VIEWS_BY_RESOURCE`: made once a thread, by copy and description.)
    by_resource::made_at(at, || by_resource::Key::srv(shadow.id(), &desc), |to| {
        // SAFETY: a live buffer and a slot of our heap.
        unsafe { host.device.CreateShaderResourceView(&shadow.buffer, Some(&desc), to) }
    });
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            };
            // SAFETY: a live buffer and a slot of our heap.
            let start = unsafe {
                host.device
                    .CreateShaderResourceView(&shadow.buffer, Some(&desc), twin);
                shadow.buffer.GetGPUVirtualAddress() + first * 4
            };
            if by > 0 && !(staged(false, 1).is_some_and(|s| s.ptr == twin.ptr) && move_raw(twin, start, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    note_bound(&shadow, bound.0, bound.1);
    Some(Some(shadow.buffer.clone()))
}

/// An unordered access view of title buffer memory at `address` (`len`
/// bytes) on its host copy, as [`buffer_srv`]; false if the copy cannot be
/// written by shaders (upload memory).
/// shortcut: what shaders write stays in the host copy; title memory (and
/// so the CPU, and copies run on the CPU) does not see it.
fn buffer_uav(
    address: u64,
    len: u64,
    mut desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let (mut shadow, home) = uav_copies(address, len, &desc)?;
    let unit = uav_unit(&desc);
    // SAFETY: a buffer view's union member.
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address + own.FirstElement * unit;
    // The title range it views ([`bound_buffer_refresh`]).
    let bound = (start, u64::from(own.NumElements) * unit);
    let mut address = address;
    if !std::sync::Arc::ptr_eq(&home, &shadow) {
        // Its own bytes: it begins where they do.
        (shadow, address) = (home, start);
        own.FirstElement = 0;
    }
    // SAFETY: a live buffer.
    let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
    if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
        once!("unordered access to a buffer whose host copy shaders cannot write");
        return None;
    }
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let offset = shadow.offset(address);
    // A structured view as a raw view of the same bytes (see `raw_window`).
    let window = (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride))
        .flatten();
    if let Some((first, count)) = window {
        buffer.FirstElement = first;
        buffer.NumElements = count;
        buffer.StructureByteStride = 0;
        buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    } else {
        if element == 0 || offset % element != 0 {
            once!(offset, element, "unordered buffer view not on an element of its host copy");
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    buffer.CounterOffsetInBytes = 0;
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    if window.is_some() {
        // (Left out at first: every structured unordered access view was then
        // refused by `buffer_view_ok` and left null, runs 15 and 16.)
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
    }
    // SAFETY: a live buffer.
    let width = unsafe { shadow.buffer.GetDesc() }.Width;
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "unordered buffer view the host would refuse left null"
        );
        return None;
    }
    let host = host()?;
    // (As in `buffer_srv`; no counter resource.)
    by_resource::made_at(at, || by_resource::Key::uav(shadow.id(), &desc), |to| {
        // SAFETY: a live buffer and a slot of our heap.
        unsafe { host.device.CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), to) }
    });
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_UAV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            };
            // SAFETY: a live buffer and a slot of our heap.
            let start = unsafe {
                host.device
                    .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), twin);
                shadow.buffer.GetGPUVirtualAddress() + first * 4
            };
            if by > 0 && !(staged(false, 1).is_some_and(|s| s.ptr == twin.ptr) && move_raw(twin, start, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    note_bound(&shadow, bound.0, bound.1);
    Some(Some(shadow.buffer.clone()))
}

/// Whether the host lets a shader view of a typed texture name another
/// format of its family (`D3D12_OPTIONS3.CastingFullyTypedFormatSupported`,
/// D3D12's relaxed casting of fully typed formats: within a family, never
/// between FLOAT and other types nor UNORM and SNORM), which [`fits`] uses
/// for sRGB and linear twins only (`VICTORY_SRGB_CAST`, on unless `0`;
/// TaynanGT, from Marvisak #331). Asked once.
fn casts_typed() -> bool {
    static CASTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CASTS.get_or_init(|| {
        if !crate::toggled!("VICTORY_SRGB_CAST") {
            return false;
        }
        let Some(host) = host() else { return false };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        // SAFETY: the query writes its own structure of the given size.
        let asked = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS3,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        let casts = asked.is_ok() && options.CastingFullyTypedFormatSupported.as_bool();
        if !casts {
            tracing::warn!(
                "the host does not cast typed formats: sRGB views of linear textures (and the reverse) read in the texture's own format"
            );
        }
        casts
    })
}

/// Whether a shader view of a typed texture of format `own` keeps its
/// own `view` format instead of taking the texture's: only an sRGB or
/// linear twin ([`crate::resource::srgb_twins`]) of a shader-resource view,
/// where the host `casts` (sRGB formats have no unordered views; asked
/// last, so other views never ask the host).
fn keeps_twin(view: u32, own: u32, unordered: bool, casts: impl FnOnce() -> bool) -> bool {
    !unordered && view != own && crate::resource::srgb_twins(view, own) && casts()
}

/// Whether the host can make a shader (or unordered access) view of
/// `texture` in `format` (none: the texture's own). The console allows any
/// view; the host refuses (and removes the device for) views without the
/// resource's permission, of typed depth, and in another format than a
/// typed resource's, but for the casts it allows. A view of a typed
/// texture in another format of its family takes the texture's format,
/// unless it is the texture's sRGB or linear twin and the host casts
/// ([`casts_typed`], [`keeps_twin`]): then it reads with (or without) the
/// sRGB curve as on the console, where it used to read without its
/// conversion (TaynanGT, from Marvisak #331).
/// shortcut: other casts within a family (UINT of UNORM, say) read as the
/// texture's own format.
fn fits(texture: &ID3D12Resource, mut format: Option<&mut DXGI_FORMAT>, unordered: bool) -> bool {
    use crate::resource::{DEPTH_FORMATS, family};
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let allowed = if unordered {
        d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    } else {
        d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
    };
    let own = d.Format.0 as u32;
    if !allowed || DEPTH_FORMATS.iter().any(|&(typed, _)| typed == own) {
        if unordered {
            crate::resource::DEPTH_UNORDERED[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        once!(
            unordered,
            format = own,
            flags = d.Flags.0,
            "view the host does not allow"
        );
        return false;
    }
    // Every family has more than one format, its typeless one first.
    let typeless = family(own) == own && family(own + 1) == own;
    if let Some(format) = format.as_deref_mut()
        && unordered
        && let Some(&(_, linear)) = crate::resource::SRGB
            .iter()
            .find(|&&(s, _)| s == format.0 as u32)
    {
        format.0 = linear as i32;
    }
    let view = format.as_ref().map_or(0, |f| f.0 as u32);
    // A typed unordered view in a format the host cannot store to
    // (B5G5R5A1_UNORM on NVIDIA) removes the device when made, in the
    // texture's own format too: the slot stays null, its writes dropped.
    // The format checked is the one the view is made in: a typed
    // texture's own unless the requested one is castable (below).
    let typed = if view == 0 || !typeless { own } else { view };
    if unordered && !(view == 0 && typeless) && !typed_store(typed) {
        once!(view = typed, own, "an unordered view in a format the host cannot store");
        return false;
    }
    if view == 0 {
        return !typeless;
    }
    // A view of a target whose format the host refuses, in the title's
    // format: in the stand-in the host copy has.
    if view != own && crate::resource::target_format(view) == own {
        if let Some(format) = format {
            *format = d.Format;
        }
        return true;
    }
    if family(view) != family(own) {
        once!(view, own, "view format of another family");
        return false;
    }
    if let Some(format) = format
        && !typeless
        && !keeps_twin(view, own, unordered, casts_typed)
    {
        *format = d.Format;
    }
    true
}

/// Whether the host stores to typed unordered views of `format`.
fn typed_store(format: u32) -> bool {
    static KNOWN: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, ok)) = known.iter().find(|(f, _)| *f == format) {
        return ok;
    }
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: DXGI_FORMAT(format as i32),
        ..Default::default()
    };
    let ok = host().is_some_and(|h| {
        // SAFETY: a plain query into a struct of its size.
        unsafe {
            h.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                size_of_val(&support) as u32,
            )
        }
        .is_ok()
            && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
    });
    known.push((format, ok));
    ok
}

/// The title's unordered access view of a depth texture, as a view of the
/// texture's colour twin `twin` ([`crate::resource::Twin`]): the same mip
/// and slices, in the colour format of the twin's family for a depth or
/// typeless format (R16_UNORM for 16-bit depth, R32_FLOAT for 32-bit; the
/// bits are the same). Without a description: mip 0 of every slice.
/// The twin of a stencil plane (R8) stands for the views of that plane
/// only, which become R8_UINT views of its one plane; `None` for a view of
/// the depth plane, which the twin does not stand for. The depth plane has
/// a twin of its own, viewed as a depth texture's without stencil: a view
/// in the format of the depth plane of a depth-stencil format (21, 46)
/// takes the twin's colour format too.
fn twin_uav(
    twin: &ID3D12Resource,
    desc: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    // SAFETY: a live resource.
    let d = unsafe { twin.GetDesc() };
    let mut desc = desc.cloned().unwrap_or_else(|| {
        let mut all = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        if d.DepthOrArraySize > 1 {
            all.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            all.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: u32::from(d.DepthOrArraySize),
                ..Default::default()
            };
        }
        all
    });
    // A stencil plane's twin (R8 typeless, 60): the title's view is of the
    // stencil plane if it names plane 1 or a stencil view format (22, 47).
    if d.Format.0 == 60 {
        let mut plane = 0;
        match desc.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2D };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2D = view;
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2DArray };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2DArray = view;
            }
            _ => {}
        }
        if plane != 1 && !matches!(desc.Format.0, 22 | 47) {
            return None;
        }
        desc.Format.0 = 62;
        return Some(desc);
    }
    // None, typeless and depth formats (R16: 0, 53, 55; R32: 0, 39, 40),
    // and those of a depth-stencil format's depth plane (19 to 21, 44 to
    // 46), for the twin of such a plane.
    desc.Format.0 = match (desc.Format.0, d.Format.0) {
        (0 | 53 | 55 | 19..=21 | 44..=46, 53) => 56,
        (0 | 39 | 40 | 19..=21 | 44..=46, 39) => 41,
        (other, _) => other,
    };
    Some(desc)
}

/// The bytes of the host's constant buffer view for a title's of `size`:
/// whole 256s, and at most the 64 KiB a shader can index. The host removes
/// the device for a larger view, and the title's heap holds such sizes in
/// slots it does not use.
fn constant_bytes(size: u32) -> u32 {
    const LARGEST: u32 = 64 << 10;
    size.min(LARGEST).next_multiple_of(256)
}

/// Makes the host descriptor for `view` at `at`: the host resource it
/// views, or `None` if it cannot.
fn make(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<Kept> {
    make_twinned(view, at, None)
}

/// [`make`]; `twin`: where the raw twin of a buffer view goes
/// ([`raw_twins`]; a constant buffer's is the same view again, other views
/// have none).
fn make_twinned(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let _made = crate::slow_calls::part(crate::slow_calls::Part::MakeView);
    let host = host()?;
    let device = &host.device;
    match view {
        // A raw view of its bytes, on 16 bytes (`VICTORY_CBV_IN_PLACE`).
        &View::Constant(address, size) if cbv::on() => cbv::make(address, size, at, twin),
        &View::Constant(address, size) => {
            let shadow = crate::shadow::find(address, u64::from(size))?;
            let gpu = shadow.gpu(address);
            if gpu % 256 != 0 {
                once!(
                    address = format_args!("{address:#x}"),
                    "constant buffer not 256-byte aligned on the host"
                );
                return None;
            }
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: gpu,
                SizeInBytes: constant_bytes(size),
            };
            // SAFETY: slots of our heap; the range lies in the host copy.
            unsafe {
                device.CreateConstantBufferView(Some(&desc), at);
                if let Some(twin) = twin {
                    device.CreateConstantBufferView(Some(&desc), twin);
                }
            }
            Some(Some(shadow.buffer.clone()))
        }
        View::Shader(resource, desc) => {
            let resource = *resource as crate::object::This;
            if let Some(copy) = crate::resource::host_copy(resource) {
                let texture = &copy.texture;
                // The title's views of textures with a stencil plane, as it
                // describes them (format, dimension, component mapping, a
                // pad, then first level, levels, plane): each distinct one
                // once. They say how its shaders read the stencil plane
                // (the lighting takes each pixel's material class and its
                // "inside a room" bit from it).
                #[cfg(feature = "diagnostics")]
                {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() }.Format.0;
                    if matches!(own, 19..=22 | 44..=47) {
                        static SEEN: Mutex<Vec<(i32, Option<[u32; 10]>)>> = Mutex::new(Vec::new());
                        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.len() < 64 && !seen.contains(&(own, *desc)) {
                            seen.push((own, *desc));
                            tracing::info!(
                                ?resource,
                                texture_format = own,
                                view = ?desc,
                                "shader view of a depth-stencil texture"
                            );
                        }
                    }
                }
                let mut desc = desc.as_ref().map(srv_desc);
                if !fits(texture, desc.as_mut().map(|d| &mut d.Format), false) {
                    return None;
                }
                // Levels on demand (`crate::tiles`): a texture made level by
                // level is shown from the first level that is the title's
                // and has memory, if the title's view starts before it (a
                // level without memory reads zeros: a black texture). The
                // title's own view mostly starts there already.
                if let Some(first) = crate::resource::first_shown(resource)
                    && first > 0
                {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() };
                    // The texture's own view (the title gave none): all of it.
                    let whole = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: own.Format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: 5768,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MostDetailedMip: 0,
                                MipLevels: u32::MAX,
                                PlaneSlice: 0,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    };
                    crate::tiles::show_from(desc.get_or_insert(whole), first, u32::from(own.MipLevels));
                }
                // A streamed texture whose larger levels the title has
                // unmapped (`VICTORY_SHOW_MAPPED=1`): shown from the first
                // level an upload that has run found mapped, as above (the
                // title's levels; `from_base` then shifts them to the copy's).
                let first = if crate::resource::show_mapped() {
                    copy.holds.visible_mip.load(std::sync::atomic::Ordering::Relaxed)
                } else {
                    0
                };
                if first > copy.base && copy.tiled.is_none() {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() };
                    let levels = u32::from(own.MipLevels) + copy.base;
                    let whole = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: own.Format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: 5768,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MostDetailedMip: copy.base,
                                MipLevels: u32::MAX,
                                PlaneSlice: 0,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    };
                    crate::tiles::show_from(desc.get_or_insert(whole), first, levels);
                    #[cfg(feature = "diagnostics")]
                    {
                        static SHOWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                        let n = SHOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if n < 20 || n.is_power_of_two() {
                            tracing::info!(first, levels, base = copy.base, shown = n + 1, "a streamed texture shown from its first level with memory");
                        }
                    }
                }
                if copy.base > 0
                    && let Some(desc) = &mut desc
                {
                    // SAFETY: a live resource.
                    let own_mips = u32::from(unsafe { texture.GetDesc() }.MipLevels);
                    from_base(desc, copy.base, own_mips);
                }
                // SAFETY: a live texture and a slot of our heap.
                unsafe {
                    device.CreateShaderResourceView(
                        texture,
                        desc.as_ref().map(std::ptr::from_ref),
                        at,
                    )
                };
                Some(Some(texture.clone()))
            } else if let (Some((data, len)), Some(desc)) =
                (crate::resource::buffer_bytes(resource), desc)
            {
                buffer_srv(data as u64, len, srv_desc(desc), at, twin)
            } else {
                None
            }
        }
        View::Unordered(resource, _counter, desc) => {
            let resource = *resource as crate::object::This;
            let Some(texture) = crate::resource::host_resource(resource) else {
                return match (crate::resource::buffer_bytes(resource), desc) {
                    (Some((data, len)), Some(desc)) => {
                        buffer_uav(data as u64, len, uav_desc(desc), at, twin)
                    }
                    _ => None,
                };
            };
            // The first such views of depth textures are logged as the
            // title describes them (format, dimension, then mip, slices and
            // plane): they say which planes shaders write, and as what.
            if crate::resource::depth_and_unordered(resource) {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 512 {
                    tracing::info!(
                        ?resource,
                        view = ?desc,
                        "unordered access view of a depth texture"
                    );
                }
            }
            let mut desc = desc.as_ref().map(uav_desc);
            // A depth texture's unordered access is its colour twin's: the
            // host gives a depth texture none.
            let twin = crate::resource::twin_resource(resource)
                .and_then(|twin| Some((twin, twin_uav(twin, desc.as_ref())?)))
                // A view of the depth plane of a texture with a stencil
                // plane: of that plane's own twin.
                .or_else(|| {
                    let twin = crate::resource::twin_plane_resource(resource)?;
                    Some((twin, twin_uav(twin, desc.as_ref())?))
                });
            let texture = match twin {
                Some((twin, view)) => {
                    desc = Some(view);
                    twin
                }
                None => texture,
            };
            if !fits(texture, desc.as_mut().map(|d| &mut d.Format), true) {
                return None;
            }
            // SAFETY: a live texture and a slot of our heap.
            unsafe {
                device.CreateUnorderedAccessView(
                    texture,
                    None::<&ID3D12Resource>,
                    desc.as_ref().map(std::ptr::from_ref),
                    at,
                )
            };
            Some(Some(texture.clone()))
        }
        View::Sampler(words) => {
            // SAFETY: 13 words in the host's layout.
            let desc = unsafe {
                std::ptr::from_ref(words)
                    .cast::<D3D12_SAMPLER_DESC>()
                    .read_unaligned()
            };
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::ConsoleSampler(words) => {
            let desc = crate::sampler::console(words);
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::Placed(unordered, resource, desc) => {
            if let Some(view) = placed_texture(view) {
                return make(&view, at);
            }
            const BUFFER: u32 = 1;
            if resource[0] != BUFFER {
                // shortcut: unordered access to a texture the title placed
                // itself is not mirrored; give it a resource as shader
                // views of such textures get when a dispatch writes one.
                // Each texture is said once (the first 64), with how many times
                // such a view was asked for so far: what shaders write through
                // them is lost.
                static SAID: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
                static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let times = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                if (said.len() < 64 && said.insert(at)) || times.is_power_of_two() {
                    tracing::warn!(
                        address = format_args!("{at:#x}"),
                        times,
                        "placed unordered texture view not mirrored (null: writes through it are lost): resource {resource:?}, view {:?}",
                        &desc[..10]
                    );
                }
                return None;
            }
            // The resource description's width, after the alignment.
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            // An empty title buffer: nothing to view, and no host copy to
            // look for (#70: such views were in flight at device removals).
            if len == 0 {
                return None;
            }
            if *unordered {
                buffer_uav(address, len, uav_desc(words), at, twin)
            } else {
                buffer_srv(address, len, srv_desc(words), at, twin)
            }
        }
    }
}

/// The view `desc` of a texture, of a host copy of its levels from `base`
/// on (`crate::resource::held_only`), which has `own_mips` levels (0: not
/// known). What it shows of larger ones, if any, is left out; a 2D array
/// view (of the one layer) counts its levels the same way, and no view
/// names a level the copy has not.
fn from_base(desc: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, base: u32, own_mips: u32) {
    let clamp = |most: &mut u32, levels: &mut u32, lod: &mut f32| {
        let lost = base.saturating_sub(*most);
        *most = most.saturating_sub(base);
        if own_mips > 0 {
            *most = (*most).min(own_mips - 1);
        }
        if *levels != u32::MAX {
            *levels = levels.saturating_sub(lost).max(1);
            if own_mips > 0 {
                *levels = (*levels).min(own_mips - *most).max(1);
            }
        }
        *lod = (*lod - base as f32).max(0.0);
    };
    match desc.ViewDimension {
        D3D12_SRV_DIMENSION_TEXTURE2D => {
            // SAFETY: the member its dimension says.
            let t = unsafe { &mut desc.Anonymous.Texture2D };
            clamp(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
            // SAFETY: the member its dimension says.
            let t = unsafe { &mut desc.Anonymous.Texture2DArray };
            clamp(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        _ => {}
    }
}

/// Writes of a slot with another view of the placed texture it showed,
/// since the start: the slot kept showing the old view.
pub(crate) static KEPT_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a slot written with another view of the placed texture it
/// shows keeps showing the old one until the new is made;
/// `VICTORY_KEEP_VIEWS=0` makes it null at once, as before.
fn keep_views() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_VIEWS").is_none_or(|v| v != "0"))
}

/// What the texture view a slot is written with has to do with the one it
/// shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kin {
    /// A view of the same placed texture ([`same_placed_texture`]).
    Same,
    /// A texture of the same description placed elsewhere (moved, or one of
    /// its kind).
    Moved,
    /// One of the same format and shape in another size: the same texture
    /// with more or fewer levels, as a title streams it.
    Sized,
    /// A view of the same dimension, of another texture.
    Other,
    /// A view no shader that reads the one can read.
    None,
}

impl Kin {
    /// Whether the slot goes on showing what it shows, by [`keep_shown`].
    fn kept(self, keep: u8) -> bool {
        match self {
            Kin::Same => true,
            Kin::Moved | Kin::Sized => keep >= 1,
            Kin::Other => keep >= 2,
            Kin::None => false,
        }
    }
}

/// [`Kin`] of the view `old`, which a slot shows, and `new`.
fn kin(old: &View, new: &View) -> Kin {
    if same_placed_texture(old, new) {
        return Kin::Same;
    }
    if let (View::Placed(false, a, from), View::Placed(false, b, to)) = (old, new) {
        if a[0] == 1 || b[0] == 1 || from[1] != to[1] {
            return Kin::None;
        }
        // (Width, 64 bits, height, depth and levels, format: words 4 to 8.)
        if a[0] == b[0] && a[2..13] == b[2..13] {
            return Kin::Moved;
        }
        let (wide, high) = ([a[4], b[4]].map(u64::from), [a[6], b[6]].map(u64::from));
        return if from[0] == to[0] && a[0] == b[0] && wide[0] * high[1] == wide[1] * high[0] {
            Kin::Sized
        } else {
            Kin::Other
        };
    }
    let dimension = |view: &View| match view {
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        View::Shader(r, Some(desc)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => desc[1],
        _ => 0,
    };
    match (dimension(old), dimension(new)) {
        (0, _) | (_, 0) => Kin::None,
        (a, b) if a == b => Kin::Other,
        _ => Kin::None,
    }
}

/// Whether a slot that is written with a view of another texture goes on
/// showing the one it shows until the new one is made and its upload has run
/// (`VICTORY_KEEP_SHOWN`): 0: never, it reads as zeros, then as the neutral
/// texture; 1: one of the same kind in another place or size; 2: any of the
/// same dimension.
fn keep_shown() -> u8 {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_KEEP_SHOWN") {
        return if on { 2 } else { 0 };
    }
    static KEEP: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| std::env::var("VICTORY_KEEP_SHOWN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1))
}

/// Slots that showed a texture and were written with a view of another,
/// since the start, by [`Kin`] (moved, sized, other, none), and those of
/// them that kept what they showed.
static REWRITTEN: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn rewritten(kin: Kin, kept: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let class = match kin {
        Kin::Moved | Kin::Same => 0,
        Kin::Sized => 1,
        Kin::Other => 2,
        Kin::None => 3,
    };
    REWRITTEN[class].fetch_add(1, Relaxed);
    REWRITTEN[4].fetch_add(u64::from(kept), Relaxed);
    let n: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(5000) {
        tracing::info!(
            "slots that showed a texture and were written with another, since the start: {} of the same kind elsewhere, {} of another size, {} others, {} of another dimension; {} of them kept what they showed meanwhile (VICTORY_KEEP_SHOWN); swaps lost, the slot still showing the other texture {} frames on: {} ({} made from the new view, {} whose new texture had no host copy yet, {} given the neutral texture; VICTORY_KEPT_SWEEP); swaps whose view the host could not make: {}",
            REWRITTEN[0].load(Relaxed),
            REWRITTEN[1].load(Relaxed),
            REWRITTEN[2].load(Relaxed),
            REWRITTEN[3].load(Relaxed),
            REWRITTEN[4].load(Relaxed),
            kept_sweep().0,
            SWEPT[0].load(Relaxed),
            SWEPT[1].load(Relaxed),
            SWEPT[2].load(Relaxed),
            SWEPT[4].load(Relaxed),
            SWEPT[3].load(Relaxed)
        );
    }
}

/// Diagnostics: whether a texture that a slot showed until its new one came
/// holds the new one's bytes (the title moved it), by the bytes their host
/// copies were filled from: equal, different, not known.
#[cfg(feature = "diagnostics")]
fn same_bytes(old: u64, new: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static SEEN: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
    let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
    let (Some(old), Some(new)) = (view(old), view(new)) else {
        return;
    };
    let held = |view: &View| {
        let View::Placed(false, resource, desc) = view else {
            return None;
        };
        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        crate::resource::texture_held(crate::resource::texture_at_made(address, resource)?)
    };
    let class = match kin(&old, &new) {
        Kin::Moved => 0,
        Kin::Same | Kin::None => return,
        _ => 3,
    };
    let which = match (held(&old), held(&new)) {
        (Some(a), Some(b)) if a == b => 0,
        (Some(a), Some(b)) if a.0 == b.0 => 1,
        _ => 2,
    };
    SEEN[class + which].fetch_add(1, Relaxed);
    let n: u64 = SEEN.iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(1000) {
        let seen: Vec<u64> = SEEN.iter().map(|n| n.load(Relaxed)).collect();
        tracing::info!(
            "slots that went on showing another texture until the new one came, since the start: of one of the same kind elsewhere {} had the new one's bytes, {} others, {} not known; of others {}, {}, {}",
            seen[0], seen[1], seen[2], seen[3], seen[4], seen[5]
        );
    }
}

/// For `crate::popwatch`, since the start: slots made null as they were
/// written with another texture, such that kept the old one, slots given the
/// neutral texture, slots made null as their memory was another's.
#[cfg(feature = "diagnostics")]
pub(crate) fn pop_causes() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    let all: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    let kept = REWRITTEN[4].load(Relaxed);
    [all.saturating_sub(kept), kept, LATE[3].load(Relaxed), STALE[0].load(Relaxed)]
}

/// Whether a slot already made from its record is told so without the lock
/// (`VICTORY_QUICK_MIRROR=0`: with it, as before).
fn quick_mirror() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUICK_MIRROR").is_none_or(|v| v != "0"))
}

/// The records last seen of a heap, held ([`HostHeap::copied_begin`]).
pub(crate) struct Copied<'a> {
    at: *mut u8,
    len: usize,
    step: usize,
    _held: std::sync::MutexGuard<'a, Vec<u8>>,
}

// SAFETY: the bytes are reached through `changes` alone, whose callers take
// parts apart from one another; the guard stays with the thread that has it.
unsafe impl Sync for Copied<'_> {}

impl Copied<'_> {
    /// The slots of `records` (as the title has them now, from slot `first`
    /// on) that are not the ones last seen, which they are from here on.
    /// (`records`: as the caller read them, through the kernel, which fails on
    /// a page the title unmapped meanwhile where a read in place would fault:
    /// the title unmaps heap pages too.)
    ///
    /// # Safety
    /// No other call beside this one has any of these slots.
    pub(crate) unsafe fn changes(&self, first: u32, records: &[u8], out: &mut Vec<u32>) {
        let at = first as usize * self.step;
        let end = (at + records.len()).min(self.len);
        if at >= end {
            return;
        }
        // SAFETY: within the records held; the caller's slots alone.
        let last = unsafe { std::slice::from_raw_parts_mut(self.at.add(at), end - at) };
        changed_records(last, &records[..end - at], self.step, first, out);
    }

    /// As [`Copied::changes`] for the `count` records of title memory at
    /// `title` (slot `first` on), 32 bytes each, read where they are, each
    /// once ([`crate::safecopy::changed`]); `bits` is room. False when a page
    /// of them could not be read: those before it are done, the others
    /// stay as last seen.
    ///
    /// # Safety
    /// As [`Copied::changes`]; `title` is title memory (read by a copy that
    /// fails where a page is not there).
    pub(crate) unsafe fn changes_in_place(&self, first: u32, title: *const u8, count: usize, bits: &mut Vec<u64>, out: &mut Vec<u32>) -> bool {
        let at = first as usize * self.step;
        let count = count.min(self.len.saturating_sub(at) / 32);
        if self.step != 32 || count == 0 {
            return true;
        }
        bits.clear();
        bits.resize(count.div_ceil(64), 0);
        // SAFETY: within the records held; the caller's slots alone.
        let whole = unsafe { crate::safecopy::changed(title, self.at.add(at), count, bits) };
        for (n, &word) in bits.iter().enumerate() {
            let mut word = word;
            while word != 0 {
                out.push(first + (n * 64) as u32 + word.trailing_zeros());
                word &= word - 1;
            }
        }
        whole
    }

    /// The `count` records last seen from slot `first` on (fewer where the
    /// heap ends).
    ///
    /// # Safety
    /// As [`Copied::changes`]: no other call beside this one has any of
    /// these slots.
    pub(crate) unsafe fn seen(&self, first: u32, count: usize) -> &[u8] {
        let at = (first as usize * self.step).min(self.len);
        let len = (count * self.step).min(self.len - at);
        // SAFETY: within the records held; the caller's slots alone.
        unsafe { std::slice::from_raw_parts(self.at.add(at), len) }
    }
}

/// The records (`step` bytes each, the first is slot `first`) that differ
/// between `last` and `records` (of one length) go into `out` and `last`.
/// Most of a changed page is as it was: it is looked at sixteen records at a
/// time.
fn changed_records(last: &mut [u8], records: &[u8], step: usize, first: u32, out: &mut Vec<u32>) {
    const AT_A_TIME: usize = 16;
    let block = AT_A_TIME * step;
    for (b, (old, new)) in last.chunks_mut(block).zip(records.chunks(block)).enumerate() {
        if old == new {
            continue;
        }
        for (n, (old, new)) in old.chunks_exact_mut(step).zip(new.chunks_exact(step)).enumerate() {
            if old != new {
                old.copy_from_slice(new);
                out.push(first + (b * AT_A_TIME + n) as u32);
            }
        }
    }
}

#[cfg(test)]
mod changed_records_tests {
    use super::changed_records;

    #[test]
    fn changed_records_are_those_that_differ_one_by_one() {
        for (step, count) in [(32usize, 128usize), (32, 2048), (16, 77), (32, 5), (32, 17)] {
            let mut seed = 7u64;
            let mut random = move || {
                seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
                (seed >> 33) as usize
            };
            let mut last: Vec<u8> = (0..step * count).map(|_| random() as u8).collect();
            let mut now = last.clone();
            let mut differ = Vec::new();
            for slot in 0..count {
                if random() % 9 == 0 {
                    now[slot * step + random() % step] ^= 1 + (random() % 255) as u8;
                    differ.push(1000 + slot as u32);
                }
            }
            let mut out = Vec::new();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert_eq!(out, differ);
            assert_eq!(last, now);
            out.clear();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert!(out.is_empty());
        }
    }
}

/// Whether both are shader views of one texture the title placed in
/// memory: the same address and the same resource description, whatever
/// part of it each shows.
fn same_placed_texture(a: &View, b: &View) -> bool {
    match (a, b) {
        (View::Placed(false, resource, desc), View::Placed(false, other, other_desc)) => {
            // (Words 1 and 13 are the filler of the description's layout, not
            // part of what a texture is: `crate::resource::texture_at`.)
            let same = |from: usize, to: usize| resource[from..to] == other[from..to];
            resource[0] != 1 && resource[0] == other[0] && same(2, 13) && desc[10..12] == other_desc[10..12]
        }
        _ => false,
    }
}

/// A shader view of a texture the title placed in memory itself, as a view
/// of the resource made for that memory (on first use).
pub(crate) fn placed_texture(view: &View) -> Option<View> {
    const BUFFER: u32 = 1;
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    if resource[0] == BUFFER {
        return None;
    }
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let texture = crate::resource::texture_at(address, resource)?;
    crate::resource::want_level(texture, crate::resource::first_mip(desc));
    Some(View::Shader(texture as usize, desc[..10].try_into().ok()))
}

/// A null view of the kind `view` is, for a slot whose view the host
/// cannot make: unordered access (to a buffer or a 2D texture) or a shader
/// view. Writes to it are dropped, reads give zeros.
fn null_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let is_buffer = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    // Unordered views: whether a buffer, and the title's view dimension.
    let (buffer, dimension) = match view {
        View::Unordered(r, _, desc) => (
            is_buffer(r) || desc.is_some_and(|d| d[1] == 1),
            desc.map(|d| d[1]),
        ),
        View::Placed(true, resource, desc) => (resource[0] == 1, Some(desc[1])),
        // Shader views of buffers read nothing through a null buffer view:
        // a null 2D view where the shader expects a buffer is a mismatch
        // the hardware does not survive in general (GPU-based validation
        // reports it).
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => {
            return null_buffer_view(at);
        }
        View::Placed(false, resource, _) if resource[0] == 1 => return null_buffer_view(at),
        // Read as raw bytes (`VICTORY_CBV_IN_PLACE`): a null raw view.
        View::Constant(..) if cbv::on() => return null_buffer_view(at),
        // Textures: a null view of the title's dimension (1D, arrays, 3D,
        // cubes), not always 2D.
        View::Shader(_, Some(desc)) => return null_like(desc, at),
        View::Placed(false, _, desc) => {
            return null_like(desc[..10].try_into().unwrap_or(&[0; 10]), at);
        }
        View::Constant(..) => {
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
            // SAFETY: a slot of our heap; a zero location makes a null view.
            return unsafe { host.device.CreateConstantBufferView(Some(&desc), at) };
        }
        _ => return null_view(at),
    };
    let desc = if buffer {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        }
    } else {
        null_uav_desc(dimension)
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
}

/// A null texture UAV of the title's view dimension (1D, 1D or 2D arrays,
/// 3D), 2D if it names none: a 2D null view where the shader writes a 3D
/// texture is a mismatch GPU-based validation reports (the world's wind
/// field, CS_CopyWindFieldBeforeUpdateWithSmooth, 2026-11-24).
fn null_uav_desc(dimension: Option<u32>) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_UINT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    match dimension.map(|d| D3D12_UAV_DIMENSION(d as i32)) {
        Some(D3D12_UAV_DIMENSION_TEXTURE1D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D;
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE1DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1DARRAY;
            desc.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE2DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE3D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
            desc.Anonymous.Texture3D = D3D12_TEX3D_UAV {
                WSize: u32::MAX,
                ..Default::default()
            };
        }
        _ => {}
    }
    desc
}

/// Whether null views are copied from the ones made once
/// ([`null_copied`]) rather than made by the driver each time
/// (`VICTORY_NULL_COPY=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs). Every slot the host cannot make a view
/// for gets one: no host copy yet, a refused or unknown view, a slot unmade
/// or swept, a dynamic block's first slot, a raw twin cleared. From
/// CubeB/paradise-fork f34b36d1 (after POMXARK 7b3fec43; it measured
/// descriptor making at 7.60 -> 5.57 ms a frame) and kylepelham/El1xr
/// a5a801f3 (a prebuilt null of each shape), GPL-3.0.
fn null_copy() -> bool {
    #[cfg(test)]
    if NULL_COPY_IN_TEST.get() {
        return true;
    }
    crate::asked!("VICTORY_NULL_COPY")
}

#[cfg(test)]
thread_local! {
    /// [`null_copy`] for this thread's nulls.
    static NULL_COPY_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The shapes of null view [`null_copied`] keeps: the plain 2D one
/// ([`made_null_view`]), the raw buffer one ([`made_null_buffer_view`]),
/// then one per title texture dimension 2..=10 ([`made_null_like`], whose
/// view depends on the dimension alone).
const NULL_SHAPES: u32 = 2 + 9;
const NULL_PLAIN: u32 = 0;
const NULL_BUFFER: u32 = 1;

/// Since the last frame line: null views copied from those made once, and
/// made by the driver ([`null_copy`] off, or no heap for them).
static NULLS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// For the frame line (`crate::host::split_line`): [`NULLS`] per frame, when
/// any.
#[cfg(feature = "diagnostics")]
pub(crate) fn null_line(frames: f64) {
    let [copied, made] = [0, 1].map(|i| NULLS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if copied + made == 0 {
        return;
    }
    let f = frames.max(1e-9);
    tracing::info!(
        "null views per frame (VICTORY_NULL_COPY {}): {:.1} copied from those made once, {:.1} made by the driver",
        if null_copy() { "on" } else { "off" },
        copied as f64 / f,
        made as f64 / f,
    );
}

/// With [`null_copy`], `at` now holds the null view of `shape` made once;
/// false if the caller is to make it.
fn null_copied(at: D3D12_CPU_DESCRIPTOR_HANDLE, shape: u32) -> bool {
    let from = null_made(shape);
    if let Some(from) = from {
        copy_one(at, from);
    }
    from.is_some()
}

/// With [`null_copy`], the null view of `shape` made once, to copy from
/// (counted as copied); else `None` (counted as made: the caller makes it).
/// The nulls are made on first use, in a heap the card does not see, by the
/// same functions that make them in place, so a copy holds the same bytes
/// (`a_copied_null_is_the_made_one`).
fn null_made(shape: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    struct Nulls {
        _heap: ID3D12DescriptorHeap,
        start: usize,
        step: usize,
    }
    // SAFETY: descriptor heaps are free-threaded; the nulls are written once,
    // before the lock hands them out, and only read after.
    unsafe impl Send for Nulls {}
    // SAFETY: as above.
    unsafe impl Sync for Nulls {}
    static NULLS_MADE: std::sync::OnceLock<Option<Nulls>> = std::sync::OnceLock::new();
    let make = || {
        let host = host()?;
        // SAFETY: plain object creation.
        let heap: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: NULL_SHAPES,
                ..Default::default()
            })
        }
        .ok()?;
        // SAFETY: a live heap.
        let (start, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
            )
        };
        let slot = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i as usize * step };
        made_null_view(slot(NULL_PLAIN));
        made_null_buffer_view(slot(NULL_BUFFER));
        // (A dimension's null at the slot of its number.)
        for dimension in 2..=10u32 {
            let mut words = [0u32; 10];
            words[1] = dimension;
            made_null_like(&words, slot(dimension));
        }
        Some(Nulls { _heap: heap, start, step })
    };
    let from = if null_copy() {
        NULLS_MADE
            .get_or_init(make)
            .as_ref()
            .map(|nulls| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: nulls.start + shape as usize * nulls.step })
    } else {
        None
    };
    NULLS[usize::from(from.is_none())].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    from
}

/// A buffer view that reads zeros (raw, as translated shaders mostly read
/// buffers).
fn null_buffer_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    if !null_copied(at, NULL_BUFFER) {
        made_null_buffer_view(at);
    }
}

/// [`null_buffer_view`] made by the driver.
fn made_null_buffer_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: 1,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

/// A texture view that reads zeros with the dimension (and mip and array
/// counts) of the title's description `words`; 2D if it names none.
fn null_like(words: &[u32; 10], at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    const TEXTURES: std::ops::RangeInclusive<u32> = 2..=10;
    if !TEXTURES.contains(&words[1]) {
        return null_view(at);
    }
    if !null_copied(at, words[1]) {
        made_null_like(words, at);
    }
}

/// [`null_like`] made by the driver (`words[1]` a texture dimension).
fn made_null_like(words: &[u32; 10], at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    // One mip, one slice or cube, plane 0: fields a null view still checks.
    let mut w = [0u32; 10];
    w[1] = words[1];
    match words[1] {
        6 => {}
        7 => w[5] = 1,
        3 | 5 | 10 => (w[5], w[7]) = (1, 1),
        _ => w[5] = 1,
    }
    let mut desc = srv_desc(&w);
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

/// A view that reads zeros, for slots whose view the host cannot make.
/// shortcut: slots with no view at all (kind unknown) get this null 2D
/// view; null buffer views there did not stop the world's low-address
/// page faults (2026-11-24, run w10), so they are not the cause.
fn null_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    if !null_copied(at, NULL_PLAIN) {
        made_null_view(at);
    }
}

/// [`null_view`] made by the driver.
fn made_null_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every null shape copied with `VICTORY_NULL_COPY` holds the bytes of
    /// the one the device makes in place (kylepelham/El1xr a5a801f3's test).
    #[test]
    fn a_copied_null_is_the_made_one() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        // SAFETY: plain object creation; a heap the card does not see, whose
        // CPU handles are its descriptors' addresses.
        let (heap, start, step) = unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    ..Default::default()
                })
                .unwrap();
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            (heap, start, step)
        };
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step };
        // SAFETY: slots of the live heap above, read after their writes.
        let bytes = |i: usize| unsafe { std::slice::from_raw_parts((start + i * step) as *const u8, step).to_vec() };
        NULL_COPY_IN_TEST.set(true);
        let copied = NULLS[0].load(std::sync::atomic::Ordering::Relaxed);
        null_view(at(0));
        made_null_view(at(1));
        assert_eq!(bytes(0), bytes(1), "plain");
        null_buffer_view(at(0));
        made_null_buffer_view(at(1));
        assert_eq!(bytes(0), bytes(1), "buffer");
        for dimension in 2..=10u32 {
            let mut words = [0u32; 10];
            words[1] = dimension;
            null_like(&words, at(0));
            made_null_like(&words, at(1));
            assert_eq!(bytes(0), bytes(1), "dimension {dimension}");
        }
        NULL_COPY_IN_TEST.set(false);
        // (Other tests' nulls may add to it meanwhile, never take from it.)
        assert!(NULLS[0].load(std::sync::atomic::Ordering::Relaxed) >= copied + 11, "every shape was copied");
        drop(heap);
    }

    /// Only an sRGB or linear twin of a shader-resource view keeps its own
    /// format, and only where the host casts; the host is asked only then.
    #[test]
    fn only_srgb_twins_keep_their_format_where_the_host_casts() {
        let never = || -> bool { panic!("asked the host for a view that is no twin") };
        // R8G8B8A8_UNORM_SRGB of R8G8B8A8_UNORM and the reverse; BC1's twins.
        for (view, own) in [(29, 28), (28, 29), (91, 87), (93, 88), (72, 71), (98, 99)] {
            assert!(keeps_twin(view, own, false, || true));
            assert!(!keeps_twin(view, own, false, || false));
            assert!(!keeps_twin(view, own, true, never));
        }
        // UINT of UNORM, the same format, SNORM of UNORM: the texture's own.
        for (view, own) in [(30, 28), (28, 28), (31, 28), (90, 87)] {
            assert!(!keeps_twin(view, own, false, never));
        }
    }

    /// A view of a host copy that begins at a later level shows the same
    /// levels of it.
    #[test]
    fn views_count_from_the_first_level_of_the_host_copy() {
        let view = |first, levels, clamp| {
            let mut desc = srv_desc(&[98, 4, 5768, 0, first, levels, 0, 0, 0, 0]);
            desc.Anonymous.Texture2D.ResourceMinLODClamp = clamp;
            from_base(&mut desc, 3, 10);
            // SAFETY: the member its dimension says.
            let t = unsafe { desc.Anonymous.Texture2D };
            (t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp)
        };
        assert_eq!(view(3, 4, 0.0), (0, 4, 0.0));
        assert_eq!(view(5, u32::MAX, 5.5), (2, u32::MAX, 2.5));
        // (Two levels the copy has not.)
        assert_eq!(view(1, 4, 0.0), (0, 2, 0.0));
        // (More levels than the copy has: as many as it has from there.)
        assert_eq!(view(5, 9, 0.0), (2, 8, 0.0));
    }

    /// A 2D array view of a host copy that begins at a later level counts
    /// its levels from the copy's first, as a 2D view does.
    #[test]
    fn array_views_count_from_the_first_level_of_the_host_copy() {
        let mut desc = srv_desc(&[98, 4, 5768, 0, 0, 0, 0, 0, 0, 0]);
        desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
        desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_SRV {
            MostDetailedMip: 5,
            MipLevels: 4,
            FirstArraySlice: 0,
            ArraySize: 1,
            PlaneSlice: 0,
            ResourceMinLODClamp: 5.5,
        };
        from_base(&mut desc, 3, 10);
        // SAFETY: the member its dimension says.
        let t = unsafe { desc.Anonymous.Texture2DArray };
        assert_eq!((t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp), (2, 4, 2.5));
    }

    /// 2D textures and arrays have a neutral stand-in, others a null view.
    #[test]
    fn a_texture_not_there_yet_has_a_neutral_stand_in() {
        let Some(host) = host() else { return };
        // SAFETY: plain heap creation and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            let view = |dimension| View::Shader(0, Some([98, dimension, 5768, 0, 0, 1, 0, 1, 0, 0]));
            assert!(neutral_for(&view(4), at).is_some());
            assert!(neutral_for(&view(5), at).is_some());
            assert!(neutral_for(&view(9), at).is_none());
            assert!(neutral_for(&view(8), at).is_none());
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }

    /// Memory past the levels a slot's view shows is not its texture's.
    #[test]
    fn a_view_of_smaller_levels_is_not_told_of_memory_past_them() {
        let mut spans = Spans::default();
        spans.note(1, 0x10000, 0x50000, true);
        spans.shows(1, 3, 0x12000);
        spans.note(2, 0x10000, 0x50000, true);
        spans.shows(2, 0, 0x50000);
        assert_eq!(spans.slots_holding(0x11000, 0x11800), vec![1, 2]);
        assert_eq!(spans.slots_holding(0x20000, 0x21000), vec![2]);
        assert_eq!(spans.slots_in(0x20000, 0x21000), vec![2]);
        spans.forget(2);
        assert!(spans.slots_in(0x20000, 0x21000).is_empty());
        assert_eq!(spans.slots_in(0x0, 0x10001), vec![1]);
    }

    /// A texture filled with less than was mapped is looked at again, but
    /// not for ever: memory that is shown and cannot be read ends it, and a
    /// filling that got everything starts the count anew.
    #[test]
    fn a_short_filling_is_looked_at_again_a_few_times() {
        // An address no other test names.
        let start = 0x7fee_1234_0000u64;
        let pending = || super::SHORT.lock().unwrap().0.remove(&start);
        for _ in 0..super::SHORT_IN_A_ROW {
            super::read_short(start);
            assert!(pending());
        }
        super::read_short(start);
        assert!(!pending());
        super::read_all(start);
        super::read_short(start);
        assert!(pending());
        super::read_all(start);
    }

    /// The unsigned twin of a 16-bit float or signed format has its layout,
    /// and only buffer views in such a format are shown as another view.
    #[test]
    fn only_16_bit_float_and_signed_buffer_views_get_an_unsigned_twin() {
        for (format, unsigned) in [(10, 12), (14, 12), (34, 36), (38, 36), (54, 57), (59, 57)] {
            assert_eq!(half_format(format), Some(unsigned));
            assert_eq!(
                crate::resource::element(format),
                crate::resource::element(unsigned),
                "format {format}"
            );
        }
        // The unsigned formats themselves, normalised 16-bit formats, and
        // wider and narrower ones.
        for other in [0, 12, 36, 57, 11, 13, 35, 37, 56, 58, 42, 17, 30, 61] {
            assert_eq!(half_format(other), None, "format {other}");
        }
        const BUFFER: u32 = 1;
        let words = |format: u32, dimension: u32| [format, dimension, 5768, 0, 0, 0, 64, 0, 0, 0];
        // R16G16B16A16_FLOAT: a buffer of halves a program moves as they are.
        assert_eq!(
            half_view(&View::Unordered(7, 0, Some(words(10, BUFFER)))),
            Some(View::Unordered(7, 0, Some(words(12, BUFFER))))
        );
        assert_eq!(
            half_view(&View::Shader(7, Some(words(54, BUFFER)))),
            Some(View::Shader(7, Some(words(57, BUFFER))))
        );
        let mut placed = [0u32; 16];
        placed[..10].copy_from_slice(&words(38, BUFFER));
        placed[10] = 0x1234_0000;
        let mut twin = placed;
        twin[0] = 36;
        let memory = [BUFFER, 0, 0, 0, 512, 0, 1, 0x1_0001, 0, 1, 0, 1, 0, 0];
        assert_eq!(
            half_view(&View::Placed(true, memory, placed)),
            Some(View::Placed(true, memory, twin))
        );
        // The title's kind (R16G16B16A16_UINT and R16_UINT buffers), a
        // texture view (dimension 4: 2D), a view without a description, a
        // constant buffer: the title's own.
        assert_eq!(
            half_view(&View::Unordered(7, 0, Some(words(12, BUFFER)))),
            None
        );
        assert_eq!(half_view(&View::Shader(7, Some(words(57, BUFFER)))), None);
        assert_eq!(half_view(&View::Unordered(7, 0, Some(words(10, 4)))), None);
        assert_eq!(half_view(&View::Shader(7, None)), None);
        assert_eq!(half_view(&View::Constant(0x1000, 256)), None);
    }

    /// The buffer views through which the integers a shader moves halves
    /// as are not what the console gives are named; the title's are not.
    #[test]
    fn views_whose_values_the_console_would_convert_are_named() {
        const BUFFER: u32 = 1;
        let words = |format: u32, dimension: u32| [format, dimension, 5768, 0, 0, 0, 64, 0, 0, 0];
        for exact in [10, 12, 14, 34, 36, 38, 54, 57, 59, 25, 30, 50, 62] {
            let view = View::Unordered(7, 0, Some(words(exact, BUFFER)));
            assert_eq!(half_inexact(&view), None, "format {exact}");
        }
        // R32_FLOAT, R32_UINT, R16G16B16A16_UNORM, R8G8B8A8_UNORM, R8_SINT,
        // and a structured or raw view (no format).
        for inexact in [41, 42, 11, 28, 64, 0] {
            let view = View::Shader(7, Some(words(inexact, BUFFER)));
            assert_eq!(half_inexact(&view), Some(inexact));
        }
        let mut placed = [0u32; 16];
        placed[..10].copy_from_slice(&words(41, BUFFER));
        let memory = [BUFFER, 0, 0, 0, 512, 0, 1, 0x1_0001, 0, 1, 0, 1, 0, 0];
        assert_eq!(half_inexact(&View::Placed(true, memory, placed)), Some(41));
        // Not a buffer view.
        assert_eq!(half_inexact(&View::Shader(7, Some(words(41, 4)))), None);
        assert_eq!(half_inexact(&View::Constant(0x1000, 256)), None);
    }

    /// The two ways a translated `buffer_load_format_d16_xyzw` and
    /// `buffer_store_format_d16_xyzw` have moved a typed buffer's 16-bit
    /// channels, on the host device, over a buffer that holds every 16-bit
    /// pattern. As unsigned integers through an unsigned view (the title's
    /// own R16G16B16A16_UINT, or the twin `half_view` gives a float one)
    /// every pattern comes back as it was. By way of floats, as before
    /// (load as floats, each to its half's bits; each half widened and
    /// stored as a float): through the title's integer view that is
    /// outside what D3D12 defines, and what the device gives is printed,
    /// not checked (1 pattern of 65,536 on the cards tried: the network
    /// that moves the title's faces computed zeros).
    #[test]
    fn halves_cross_an_unsigned_buffer_view_unchanged() {
        const MOVES: &str = r#"
#define RS "DescriptorTable(UAV(u0, numDescriptors=2))"
#ifdef BY_FLOATS
RWBuffer<float4> from : register(u0);
RWBuffer<float4> to : register(u1);
#else
RWBuffer<uint4> from : register(u0);
RWBuffer<uint4> to : register(u1);
#endif
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void BY_FLOATS_OR_NOT(uint3 id : SV_DispatchThreadID) {
#ifdef BY_FLOATS
    uint4 h = f32tof16(from[id.x]);
#else
    uint4 h = from[id.x] & 0xffff;
#endif
    uint low = h.x | h.y << 16;
    uint high = h.z | h.w << 16;
#ifdef BY_FLOATS
    to[id.x] = float4(f16tof32(low), f16tof32(low >> 16), f16tof32(high), f16tof32(high >> 16));
#else
    to[id.x] = uint4(low & 0xffff, low >> 16, high & 0xffff, high >> 16);
#endif
}
"#;
        const ELEMENTS: usize = 1 << 14;
        const BYTES: u64 = ELEMENTS as u64 * 8;
        const TITLES: u32 = 12; // R16G16B16A16_UINT
        let Some(host) = host() else {
            return; // no host GPU
        };
        let heap: ID3D12DescriptorHeap = {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            // SAFETY: plain heap creation.
            unsafe { host.device.CreateDescriptorHeap(&desc) }.expect("a view heap")
        };
        // How many of the 65,536 patterns come back as they were, moved by
        // the program `by_floats` or not, through views in `format`.
        let moved = |by_floats: bool, format: u32| -> usize {
            let source = if by_floats {
                MOVES
                    .replace("BY_FLOATS_OR_NOT", "main")
                    .replace("#ifdef BY_FLOATS", "#if 1")
            } else {
                MOVES
                    .replace("BY_FLOATS_OR_NOT", "main")
                    .replace("#ifdef BY_FLOATS", "#if 0")
            };
            let code = crate::host::compile(
                &source,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
            .expect("the test's shader");
            let (from, filled) = host.shared_buffer(BYTES).expect("a buffer");
            let (to, result) = host.shared_buffer(BYTES).expect("a buffer");
            // SAFETY: the shader's own root signature and plain creation
            // calls; both mappings hold `BYTES` bytes; the views are of
            // live buffers, in slots of the heap made above; an open list.
            unsafe {
                let root: ID3D12RootSignature = host
                    .device
                    .CreateRootSignature(0, &code)
                    .expect("a root signature");
                let pso: ID3D12PipelineState = host
                    .device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: code.as_ptr().cast(),
                            BytecodeLength: code.len(),
                        },
                        ..Default::default()
                    })
                    .expect("a pipeline");
                let filled = std::slice::from_raw_parts_mut(filled.cast::<u16>(), ELEMENTS * 4);
                for (pattern, half) in filled.iter_mut().enumerate() {
                    *half = pattern as u16;
                }
                std::ptr::write_bytes(result, 0xee, BYTES as usize);
                let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT(format as i32),
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            NumElements: ELEMENTS as u32,
                            ..Default::default()
                        },
                    },
                };
                let start = heap.GetCPUDescriptorHandleForHeapStart();
                let step = host
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                host.device.CreateUnorderedAccessView(
                    &from,
                    None::<&ID3D12Resource>,
                    Some(&view),
                    start,
                );
                let second = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: start.ptr + step,
                };
                host.device.CreateUnorderedAccessView(
                    &to,
                    None::<&ID3D12Resource>,
                    Some(&view),
                    second,
                );
                let list = host.new_list().expect("a host list");
                list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.list.SetComputeRootSignature(&root);
                list.list.SetPipelineState(&pso);
                list.list
                    .SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
                list.list.Dispatch(ELEMENTS as u32 / 64, 1, 1);
                list.close();
                host.execute(&[&list]);
                assert!(
                    host.device.GetDeviceRemovedReason().is_ok(),
                    "the device, after views in format {format}"
                );
                let result = std::slice::from_raw_parts(result.cast::<u16>(), ELEMENTS * 4);
                (0..=u16::MAX)
                    .filter(|&p| result[usize::from(p)] == p)
                    .count()
            }
        };
        // A float view of halves is shown as the title's kind of view.
        assert_eq!(half_format(10), Some(TITLES));
        let unsigned = moved(false, TITLES);
        let by_floats = moved(true, TITLES);
        eprintln!(
            "halves through an R16G16B16A16_UINT buffer view: {unsigned} of 65536 patterns came back unchanged moved as unsigned integers, {by_floats} moved by way of floats"
        );
        assert_eq!(
            unsigned, 65_536,
            "patterns unchanged, moved as unsigned integers"
        );
    }

    /// A null texture UAV keeps the title's dimension (3D for the world's
    /// wind field), and is 2D when the title names none.
    #[test]
    fn null_uavs_keep_the_titles_dimension() {
        let d = null_uav_desc(Some(8));
        assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);
        // SAFETY: the member the dimension names.
        assert_eq!(unsafe { d.Anonymous.Texture3D.WSize }, u32::MAX);
        let d = null_uav_desc(Some(5));
        assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE2DARRAY);
        // SAFETY: the member the dimension names.
        assert_eq!(unsafe { d.Anonymous.Texture2DArray.ArraySize }, 1);
        let dimension = |d| null_uav_desc(d).ViewDimension;
        assert_eq!(dimension(Some(2)), D3D12_UAV_DIMENSION_TEXTURE1D);
        assert_eq!(dimension(Some(4)), D3D12_UAV_DIMENSION_TEXTURE2D);
        assert_eq!(dimension(None), D3D12_UAV_DIMENSION_TEXTURE2D);
        // Multisampled UAVs need a cap; they stay 2D.
        assert_eq!(dimension(Some(6)), D3D12_UAV_DIMENSION_TEXTURE2D);
    }

    /// What the texture code asks of the spans (levels on demand): where
    /// the next texture starts inside a span, the lowest level a view of a
    /// texture shows, and a texture's slots.
    #[test]
    fn spans_say_the_next_start_and_the_lowest_level_viewed() {
        let mut spans = Spans::default();
        // A 512x512 texture of 0x56000 bytes viewed from levels 3 and 1,
        // and the next one 0x6000 after it (run 188).
        spans.note(1, 0x1_0000, 0x1_0000 + 0x5_6000, true);
        spans.shows(1, 3, u64::MAX);
        spans.note(2, 0x1_0000, 0x1_0000 + 0x5_6000, true);
        spans.shows(2, 1, u64::MAX);
        spans.note(3, 0x1_6000, 0x1_6000 + 0x5_6000, true);
        assert_eq!(spans.next_start(0x1_0000, 0x1_0000 + 0x5_6000), Some(0x1_6000));
        assert_eq!(spans.next_start(0x1_6000, 0x1_6000 + 0x5_6000), None);
        assert_eq!(spans.first_viewed(0x1_0000), Some(1));
        assert_eq!(spans.first_viewed(0x1_6000), None);
        assert_eq!(spans.slots_at(0x1_0000), vec![1, 2]);
        // The view from level 1 goes: the texture is viewed from level 3.
        spans.forget(2);
        assert_eq!(spans.first_viewed(0x1_0000), Some(3));
    }

    /// Views of one placed texture are told from views of others by the
    /// address and the resource description, not by what they show.
    #[test]
    fn views_of_one_placed_texture_are_told_by_address_and_description() {
        let texture = [3, 0, 0, 0, 512, 0, 512, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], first_mip: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[4], desc[5], desc[10], desc[11]) = (98, 4, first_mip, 8 - first_mip, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let low = view(texture, 3, 0x1000_0000);
        // more mips of the same texture
        assert!(same_placed_texture(&low, &view(texture, 0, 0x1000_0000)));
        // another address, another description, a buffer, an unordered view
        assert!(!same_placed_texture(&low, &view(texture, 3, 0x2000_0000)));
        let mut wider = texture;
        wider[4] = 1024;
        assert!(!same_placed_texture(&low, &view(wider, 3, 0x1000_0000)));
        let mut buffer = texture;
        buffer[0] = 1;
        assert!(!same_placed_texture(&view(buffer, 3, 0x1000_0000), &view(buffer, 3, 0x1000_0000)));
        let View::Placed(_, resource, desc) = low.clone() else { unreachable!() };
        assert!(!same_placed_texture(&low, &View::Placed(true, resource, desc)));
        assert!(!same_placed_texture(&low, &View::Shader(0, None)));
    }

    #[test]
    fn ranges_that_touch_are_one() {
        let mut ranges = vec![(40, 50), (30, 40), (35, 40), (10, 20), (45, 60), (60, 61), (1, 1)];
        join(&mut ranges);
        assert_eq!(ranges, [(1, 1), (10, 20), (30, 61)]);
        join(&mut ranges);
        assert_eq!(ranges.len(), 3);
    }

    /// Typed buffer views of integer formats are marked in the table of
    /// strides; float, normalized, raw and structured ones are not.
    #[test]
    fn integer_typed_buffer_views_are_marked_in_the_table_of_strides() {
        use victory_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
        // Format, dimension (buffer), first element, count, stride, counter, flags.
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        assert_eq!(view_kind(&uav(12, 0, 0)), VIEW_INTEGER, "R16G16B16A16_UINT");
        assert_eq!(view_kind(&uav(59, 0, 0)), VIEW_INTEGER | VIEW_SIGNED, "R16_SINT");
        assert_eq!(view_kind(&uav(10, 0, 0)), 0, "R16G16B16A16_FLOAT");
        assert_eq!(view_kind(&uav(58, 0, 0)), 0, "R16_SNORM");
        assert_eq!(view_kind(&uav(39, 0, 1)), 0, "raw");
        assert_eq!(view_kind(&uav(0, 16, 0)), 0, "structured");
        assert_eq!(view_stride(&uav(12, 0, 0)), Some(8));
    }

    /// What may stand for a texture that is not there yet: one of its kind in
    /// another place or size; another one only if asked; nothing a shader
    /// cannot read in its place.
    #[test]
    fn a_slot_shows_on_what_can_stand_for_its_new_texture() {
        let texture = [3, 0, 0, 0, 512, 0, 256, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], format: u32, dimension: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[10], desc[11]) = (format, dimension, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let old = view(texture, 98, 4, 0x1000_0000);
        let mut twice = texture;
        (twice[4], twice[6], twice[7]) = (1024, 512, 0x9_0001);
        let mut square = texture;
        square[6] = 512;
        let mut buffer = texture;
        buffer[0] = 1;
        assert_eq!(kin(&old, &view(texture, 98, 4, 0x1000_0000)), Kin::Same);
        assert_eq!(kin(&old, &view(texture, 98, 4, 0x2000_0000)), Kin::Moved);
        assert_eq!(kin(&old, &view(twice, 98, 4, 0x2000_0000)), Kin::Sized);
        assert_eq!(kin(&old, &view(square, 98, 4, 0x2000_0000)), Kin::Other);
        assert_eq!(kin(&old, &view(twice, 83, 4, 0x2000_0000)), Kin::Other);
        assert_eq!(kin(&old, &view(texture, 98, 9, 0x2000_0000)), Kin::None);
        assert_eq!(kin(&old, &view(buffer, 98, 1, 0x2000_0000)), Kin::None);
        for (kin, kept) in [(Kin::Same, [true; 3]), (Kin::Moved, [false, true, true]), (Kin::Sized, [false, true, true]), (Kin::Other, [false, false, true]), (Kin::None, [false; 3])] {
            assert_eq!([0, 1, 2].map(|keep| kin.kept(keep)), kept, "{kin:?}");
        }
    }

    /// A constant buffer view larger than the host takes is cut to what it
    /// takes: the device, which such a view removes, stays.
    #[test]
    fn an_oversized_constant_buffer_view_leaves_the_device_alive() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        // SAFETY: a plain device query.
        let alive = || unsafe { host.device.GetDeviceRemovedReason() }.is_ok();
        // Made first: an allocation that fails on a removed device must not
        // end the test early.
        let (buffer, _) = host.upload_buffer(1 << 20).expect("an upload buffer");
        let memory = vec![0u8; 2 << 20];
        let at = (memory.as_ptr() as u64).next_multiple_of(64 << 10);
        for size in [969_472u32, 896_256] {
            assert!(make(&View::Constant(at, size), heap.cpu(0)).is_some());
            assert!(alive(), "a view of {size} bytes");
        }
        // SAFETY: a live upload buffer.
        heap.constant_at(1, &buffer, unsafe { buffer.GetGPUVirtualAddress() }, 969_472);
        assert!(alive(), "a view of the list's own memory");
        assert_eq!(constant_bytes(480), 512);
        assert_eq!(constant_bytes(64 << 10), 64 << 10);
        assert_eq!(constant_bytes(u32::MAX), 64 << 10);
    }

    /// A null 3D UAV made on the real device leaves it alive.
    #[test]
    fn null_3d_uav_is_accepted_by_the_device() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let view = View::Unordered(0, 0, Some([28, 8, 0, 0, 0, 0, 0, 0, 0, 0]));
        null_for(&view, heap.cpu(0));
        // SAFETY: a plain device query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// Dynamic slots stay taken until given back, and runs do not wrap.
    #[test]
    fn a_structured_view_made_raw_passes_the_host_check() {
        // 100 elements of 20 bytes from element 8, in a copy that starts 32
        // bytes before the view's memory: bytes 192..2192.
        let (first, count) = raw_window(32, 8, 100, 20).unwrap();
        assert_eq!((first, count), (48, 500));
        assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 4096));
        // the format a raw view must name; the structured one's is refused
        assert!(!buffer_view_ok(DXGI_FORMAT_UNKNOWN, first, count, 0, true, 4096));
        // past the buffer, not on 16 bytes, no elements
        assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 2000));
        assert!(raw_window(4, 0, 100, 20).is_none());
        assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 0, 0, 0, true, 4096));
        // a structured view the host takes as it is
        assert!(buffer_view_ok(DXGI_FORMAT_UNKNOWN, 1, 10, 12, false, 4096));
    }

    /// The raw twin of a view shows the same bytes: typed and structured ones
    /// that begin on 16 bytes, whole dwords, none past the buffer.
    #[test]
    fn raw_twins_show_the_views_bytes() {
        let (u16s, u32s, none) = (DXGI_FORMAT(57), DXGI_FORMAT(42), DXGI_FORMAT_UNKNOWN);
        assert_eq!(twin_window(u32s, 4, 10, 0, false, 4096), Some((4, 10, 0)));
        assert_eq!(twin_window(u16s, 8, 7, 0, false, 4096), Some((4, 4, 0)));
        // the last dword would reach past the buffer
        assert_eq!(twin_window(u16s, 8, 7, 0, false, 30), Some((4, 3, 0)));
        assert_eq!(twin_window(none, 2, 3, 24, false, 4096), Some((12, 18, 0)));
        assert_eq!(twin_window(DXGI_FORMAT_R32_TYPELESS, 8, 5, 0, true, 4096), Some((8, 5, 0)));
        // where no raw view begins: from the 16 bytes below
        assert_eq!(twin_window(none, 1, 3, 24, false, 4096), Some((4, 20, 8)));
        assert_eq!(twin_window(u32s, 1, 10, 0, false, 4096), Some((0, 11, 4)));
        assert_eq!(twin_window(u32s, 1, 10, 0, false, 4), None);
    }

    /// What a slot is made as is made beside the heap and copied in whole: the
    /// slot's descriptor is the one the view has, and each thread makes its
    /// own.
    #[test]
    fn views_are_made_beside_the_heap_and_copied_in() {
        let Some(host) = host() else {
            return; // no host GPU here
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let (Some(a), Some(b)) = (staged(false, 0), staged(false, 1)) else {
            return;
        };
        assert_ne!(a.ptr, b.ptr);
        assert_ne!(Some(a.ptr), std::thread::spawn(|| staged(false, 0).map(|h| h.ptr)).join().unwrap());
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let index = heap.dynamic(1).unwrap();
        let bytes = |at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let mut bytes = [0u8; 32];
            crate::host::read_into(at.ptr as *const u8, &mut bytes).then_some(bytes)
        };
        heap.raw_at(index, &buffer, 64, 1024);
        let (slot, beside) = (bytes(heap.cpu(index)), bytes(staged(false, 0).unwrap()));
        assert_eq!(slot, beside, "copied as it was made");
        heap.null_raw_at(index);
        assert_ne!(bytes(heap.cpu(index)), slot, "another view since");
        // SAFETY: a plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// A raw view moved on by some dwords says so in its descriptor, on a
    /// card whose descriptors are what we take them for; on another nothing
    /// is changed.
    #[test]
    fn a_raw_view_is_moved_only_where_its_descriptor_says_where_it_is() {
        let (Some(host), Some(at)) = (host(), staged(false, 1)) else {
            return; // no host GPU here
        };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 8,
                    NumElements: 100,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: this thread's slot, a live buffer.
        let start = unsafe {
            host.device.CreateShaderResourceView(&buffer, Some(&desc), at);
            buffer.GetGPUVirtualAddress() + 32
        };
        let words = || {
            let mut bytes = [0u8; 32];
            assert!(crate::host::read_into(at.ptr as *const u8, &mut bytes));
            bytes
        };
        let before = words();
        assert!(!move_raw(at, start + 16, 400, 8), "another address");
        assert!(!move_raw(at, start, 404, 8), "another size");
        assert!(!move_raw(at, start, 400, 400), "nothing left");
        assert_eq!(words(), before);
        if move_raw(at, start, 400, 8) {
            let moved = words();
            assert_eq!(moved[..8], (start + 8).to_le_bytes());
            assert_eq!(moved[8..12], 392u32.to_le_bytes());
            assert_eq!(moved[12..], before[12..]);
        } else {
            assert_eq!(words(), before);
        }
    }

    /// Views that begin where no host view can: raw ones off 16 bytes,
    /// structured ones off their elements (and off 16 bytes, where they are
    /// made raw), typed ones off theirs.
    #[test]
    fn views_off_their_elements_are_told() {
        // the colour table bakes' parameter block: raw, 8 bytes into its window
        assert!(off_elements(8, 0, true, 4));
        assert!(!off_elements(0, 0, true, 4));
        assert!(!off_elements(48, 0, true, 4));
        // 456-byte elements: at one of them, on 16 bytes, at neither
        assert!(!off_elements(456, 456, false, 0));
        assert!(!off_elements(32, 456, false, 0));
        assert!(off_elements(100, 456, false, 0));
        // A typed view of 12-byte elements on 16 bytes and not on an element.
        assert!(off_elements(23_702_896, 0, false, 12));
        assert!(!off_elements(48, 0, false, 12));
        assert!(!off_elements(12, 0, false, 4));
        assert!(off_elements(12, 0, false, 8));
    }

    /// Such a view is made on a copy of its own bytes, and that copy is the one
    /// brought up to date for it; another's is its buffer's.
    #[test]
    fn views_off_their_elements_get_a_copy_of_their_bytes() {
        let Some(host) = host() else {
            return; // no host GPU here
        };
        let memory = vec![0u64; 1 << 13];
        let start = (memory.as_ptr() as u64).next_multiple_of(4096);
        // SAFETY: a plain CPU-side heap of one view.
        let cpu: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .unwrap();
        // SAFETY: a live heap.
        let at = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() };
        // Memory placed at `address`, seen as the title passes it: raw, 32
        // dwords, or four 456-byte elements.
        let view = |address: u64, raw: bool| {
            let resource: [u32; 14] = [1, 0, 0, 0, 4 * 456, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            let words = if raw {
                [39, 1, 5768, 0, 0, 0, 32, 0, 1, 0]
            } else {
                [0, 1, 5768, 0, 0, 0, 4, 456, 0, 0]
            };
            desc[..10].copy_from_slice(&words);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, resource, desc)
        };
        let width = |v: &View| {
            let made = make(v, at).expect("a view").expect("a buffer");
            // SAFETY: a live buffer.
            unsafe { made.GetDesc() }.Width
        };
        for (off, raw, len) in [(8, true, 128u64), (8, false, 4 * 456)] {
            let v = view(start + off, raw);
            assert_eq!(width(&v), len.next_multiple_of(256));
            let (copy, address, bytes) = buffer_copy(&v).unwrap();
            assert_eq!((copy.span(), address, bytes), ((start + off, len), start + off, len));
        }
        for (off, raw) in [(16, true), (32, false)] {
            let v = view(start + off, raw);
            let (copy, ..) = buffer_copy(&v).unwrap();
            assert_ne!(copy.span().0, start + off, "its buffer's copy");
            // SAFETY: a live buffer.
            assert_eq!(width(&v), unsafe { copy.buffer.GetDesc() }.Width);
        }
    }

    /// The queue of textures picked by index serves the slots looked at
    /// before first, then the newest write and the oldest in turns; a
    /// slot whose memory is not there is looked at again after
    /// 1, 2, 4 frames up to the limit; and what the pass reports about a
    /// slot written again meanwhile is dropped.
    /// The marks say what the queue holds after every change of it.
    #[test]
    fn the_texture_queue_marks_what_it_holds() {
        let marks = std::sync::Arc::new(QueueMarks::new(32));
        let mut q = TextureQueue::with_marks(marks.clone());
        let marked = |i: u32| marks.get(i).unwrap() != 0;
        q.written(1, 0, 0, false);
        q.written(2, 0, 0, true);
        assert!(marked(1) && marked(2) && !marked(3));
        let write = q.slots[&1].write;
        assert_eq!(marks.get(1), Some(write));
        // Made from a view it holds: as it was.
        q.written(1, 1, 0, true);
        assert_eq!(marks.get(1), Some(write));
        q.done(1, write);
        assert!(!marked(1));
        q.changed(1, 2, 2);
        assert!(marked(1));
        q.remove(1);
        q.remove(2);
        assert!(!marked(1) && !marked(2));
        // Past the marks: not known.
        assert_eq!(marks.get(40), None);
        assert_eq!(QueueMarks::default().get(0), None);
    }

    /// The slots due come in their order with what the queue knew of each
    /// (a slot uploaded whole and waiting for a look again), as asked slot
    /// by slot.
    #[test]
    fn the_slots_due_come_with_what_is_known_of_them() {
        let mut q = TextureQueue::default();
        for i in 0..6u32 {
            q.written(30 + i, 1, 0, false);
        }
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let w31 = write(&q, 31);
        q.recheck(31, w31, 5, (0x2000, 4096, 9, 0, 2, 0));
        let w32 = write(&q, 32);
        q.later(32, w32, 2, 4);
        let w33 = write(&q, 33);
        q.partly(33, w33, 3, 100);
        for max in [100, 3, 1, 0] {
            let (order, known) = q.due_and_census(u64::MAX).0.ordered(max);
            assert_eq!(order, q.due(u64::MAX, max));
            assert_eq!(known.len(), order.len());
            for (&(index, _), knew) in order.iter().zip(&known) {
                assert_eq!(*knew, q.checked(index));
            }
        }
        let (_, known) = q.due_and_census(u64::MAX).0.ordered(100);
        assert_eq!(known.iter().filter(|k| k.is_some()).count(), 1);
    }

    /// A slot uploaded while partly mapped and looked at again
    /// (`VICTORY_RECHECK_PARTLY`, nightmarecatt/VIctory-NVIDIA e3b717c7)
    /// keeps the bytes that were mapped with its fingerprint; one uploaded
    /// whole has none.
    #[test]
    fn a_partly_mapped_upload_is_looked_at_with_its_mapped_bytes() {
        let mut q = TextureQueue::default();
        for i in 0..2u32 {
            q.written(40 + i, 1, 0, false);
        }
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let (w40, w41) = (write(&q, 40), write(&q, 41));
        q.recheck(40, w40, 6, (0x3000, 8192, 5, 0, 4, 4096));
        q.recheck(41, w41, 6, (0x9000, 8192, 6, 0, 4, 0));
        assert_eq!(q.checked(40), Some((0x3000, 8192, 5, 0, 4, 4096)));
        assert_eq!(q.checked(41), Some((0x9000, 8192, 6, 0, 4, 0)));
        assert_eq!(q.slots[&40].mapped, 4096);
        // Still due at its frame, and handed out with what is known of it.
        let (order, known) = q.due_and_census(u64::MAX).0.ordered(100);
        let at = order.iter().position(|d| d.0 == 40).unwrap();
        assert_eq!(known[at], Some((0x3000, 8192, 5, 0, 4, 4096)));
    }

    /// What the pass tells of several slots at once ends as told slot by
    /// slot, a write the queue does not hold any more dropped.
    #[test]
    fn slots_told_together_end_as_told_one_at_a_time() {
        let (Some(a), Some(b)) = (HostHeap::new(false, 8), HostHeap::new(false, 8)) else {
            return; // no host GPU
        };
        for heap in [&a, &b] {
            for i in 0..6 {
                heap.queue_texture(i, true, false, 10);
            }
        }
        let due = |heap: &HostHeap, at: u64| heap.texture_slots_due(at, 8).0;
        let handed = due(&a, u64::MAX);
        assert_eq!(handed, due(&b, u64::MAX));
        let w = |i: u32| handed.iter().find(|d| d.0 == i).unwrap().1;
        let what = [
            (0, Told::Done(None)),
            (1, Told::Done(Some((12, 4096)))),
            (2, Told::Recheck(14, (0x1000, 8192, 7, 0, 10, 4096))),
            (3, Told::Later(10, 4)),
            (4, Told::Held(30)),
            (5, Told::Done(None)),
        ];
        let mut told: Vec<_> = what.iter().map(|&(i, t)| (i, if i == 5 { 0 } else { w(i) }, t)).collect();
        a.texture_slots_told(&mut told);
        assert!(told.is_empty());
        b.texture_slot_done(0, w(0), None);
        b.texture_slot_done(1, w(1), Some((12, 4096)));
        b.texture_slot_recheck(2, w(2), 14, (0x1000, 8192, 7, 0, 10, 4096));
        b.texture_slot_later(3, w(3), 10, 4);
        b.texture_slot_held(4, w(4), 30);
        b.texture_slot_done(5, 0, None);
        for at in [10, 11, 12, 14, 30, u64::MAX] {
            assert_eq!(due(&a, at), due(&b, at), "due at {at}");
        }
        for i in 0..6 {
            assert_eq!(a.texture_slot_checked(i), b.texture_slot_checked(i));
            assert_eq!(a.texture_slot_mapped(i), b.texture_slot_mapped(i));
            assert_eq!(a.texture_slot_write(i).map(|w| w != 0), b.texture_slot_write(i).map(|w| w != 0));
        }
    }

    #[test]
    fn the_texture_queue_serves_the_newest_writes_first() {
        let mut q = TextureQueue::default();
        // Slots 10..18 written in frames 1..9, slot 5 last.
        for i in 0..8u32 {
            q.written(10 + i, u64::from(i) + 1, 0, false);
        }
        q.written(5, 9, 0, false);
        let order: Vec<u32> = q.due(9, 100).into_iter().map(|d| d.0).collect();
        // newest, oldest, newest, oldest, and so on
        assert_eq!(order, [5, 10, 17, 11, 16, 12, 15, 13, 14]);
        assert_eq!(q.due(9, 2).len(), 2);
        assert_eq!(q.census(9), [9, 9, 0, 0, 8]);
        // Slot 17's memory is not mapped: again next frame, then in 2, 4, 4.
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let w17 = write(&q, 17);
        let mut frame = 9;
        for wait in [1, 2, 4, 4] {
            q.later(17, w17, frame, 4);
            assert!(!q.due(frame + wait - 1, 100).iter().any(|d| d.0 == 17));
            frame += wait;
            // Due again, and ahead of every slot never looked at.
            assert_eq!(q.due(frame, 100)[0].0, 17);
        }
        assert_eq!(q.census(9)[2], 1);
        // The census made with the slots due is the census.
        for at in [0, 9, frame, u64::MAX] {
            assert_eq!(q.due_and_census(at).1, q.census(at));
        }
        q.done(17, w17);
        assert!(!q.due(u64::MAX, 100).iter().any(|d| d.0 == 17));
        // Uploaded with part of its memory there: kept, with what was there.
        let w16 = write(&q, 16);
        q.partly(16, w16, 12, 4096);
        assert_eq!(q.mapped(16), 4096);
        assert_eq!(q.due(12, 100)[0].0, 16);
        // The title writes slot 16 again while the pass works on it: what
        // the pass then says about the old write changes nothing.
        q.written(16, 13, 0, false);
        q.done(16, w16);
        q.later(16, w16, 13, 4);
        assert_eq!(q.mapped(16), 0);
        assert_eq!(q.due(13, 100)[0].0, 16);
        // A draw that makes the host slot (`seen`) keeps what the queue knows,
        let w15 = write(&q, 15);
        q.partly(15, w15, 20, 8192);
        q.written(15, 14, 0, true);
        assert_eq!(q.mapped(15), 8192);
        // and queues a slot the queue did not hold.
        q.written(99, 14, 0, true);
        assert!(q.due(14, 100).iter().any(|d| d.0 == 99));
        // A write due later (a table's slot) is not handed out before.
        q.written(98, 14, 16, false);
        assert!(!q.due(15, 100).iter().any(|d| d.0 == 98));
        assert!(q.due(16, 100).iter().any(|d| d.0 == 98));
    }

    /// Slots looked at before and slots never looked at are served in
    /// turns, one looked at before first: a pass that can take only some
    /// of a backlog of slots streaming in a part at a time still reaches
    /// the slots never looked at.
    #[test]
    fn the_texture_queue_serves_looked_at_and_fresh_slots_in_turns() {
        let mut q = TextureQueue::default();
        // Slots 100..110 looked at before (their memory not there yet).
        for i in 0..10u32 {
            q.written(100 + i, 1, 0, false);
        }
        for i in 0..10u32 {
            let w = q.due(u64::MAX, 100).iter().find(|d| d.0 == 100 + i).unwrap().1;
            q.later(100 + i, w, 1, 1);
        }
        // Slots 1..4 never looked at.
        for i in 1..4u32 {
            q.written(i, 2, 0, false);
        }
        let order: Vec<u32> = q.due(10, 6).into_iter().map(|d| d.0).collect();
        assert_eq!(order.len(), 6);
        assert!(order[0] >= 100, "a slot looked at before comes first: {order:?}");
        assert_eq!(order.iter().filter(|&&i| i < 100).count(), 3, "every fresh slot is reached: {order:?}");
    }

    /// Slots held back for lack of room on the card are not handed out
    /// until their frame, keep their place, are not counted as waiting
    /// for their memory, and all come back at once when the card has room;
    /// a slot written again meanwhile is the title's new write.
    #[test]
    fn slots_held_for_lack_of_room_come_back_when_there_is_room() {
        let mut q = TextureQueue::default();
        for i in 0..4u32 {
            q.written(20 + i, 1, 0, false);
        }
        let due = q.due(1, 100);
        assert_eq!(due.len(), 4);
        // The card is full: slots 20 and 21 are held back until frame 101.
        for &(index, write) in due.iter().filter(|d| d.0 < 22) {
            q.hold(index, write, 101);
        }
        let now: Vec<u32> = q.due(2, 100).into_iter().map(|d| d.0).collect();
        assert!(!now.contains(&20) && !now.contains(&21));
        assert!(now.contains(&22) && now.contains(&23));
        assert_eq!(q.census(2)[2], 0, "held slots do not wait for their memory");
        // Due again at their frame, in the order they had.
        assert_eq!(q.due(101, 100), due);
        // Slot 21 is written again while held: due as written.
        q.written(21, 3, 0, false);
        assert!(q.due(3, 100).iter().any(|d| d.0 == 21));
        // Room again at frame 5: slot 20 is due at once, and only it was
        // still held as it was.
        assert_eq!(q.room(5), 1);
        assert!(q.due(5, 100).iter().any(|d| d.0 == 20));
        assert_eq!(q.room(6), 0);
    }

    /// Textures of which only the smallest levels are held, packed into
    /// one another's address range (the three of run 188: 0x2c000 bytes
    /// each at full size, their starts 0x2000 and 0x4000 apart): writing
    /// any of them, in any order and again, leaves the others.
    #[test]
    fn packed_neighbours_stay() {
        let mut spans = Spans::default();
        assert_eq!(spans.rule, Rule::Start);
        let at = 0xb_86bf_8000u64;
        let (a, b, c) = (at, at + 0x2000, at + 0x6000);
        assert!(spans.note(105_998, a, a + 0x2c000, true).is_empty());
        assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
        assert!(spans.note(108_521, c, c + 0x2c000, true).is_empty());
        // The first written again (as a title does when levels arrive),
        // from another slot too: its span reaches over the other two.
        assert!(spans.note(7, a, a + 0x2c000, true).is_empty());
        assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
        let mut all = spans.slots_in(0, u64::MAX);
        all.sort_unstable();
        assert_eq!(all, [7, 105_998, 106_004, 108_521]);
        // A draw makes a slot of the second texture: it is one of them.
        assert!(spans.note(9, b, b + 0x2c000, false).is_empty());
        assert_eq!(spans.by_slot.get(&9), Some(&b));
    }

    /// A texture written where another starts replaces it: at the same
    /// address with another length, or inside the block of its smallest
    /// levels. The packed neighbours of the one replaced stay.
    #[test]
    fn a_texture_written_at_the_start_of_another_replaces_it() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        // Another length from the same start: slot 1 is stale, slot 2 not.
        assert_eq!(spans.note(3, at, at + 0xb000, true), [1]);
        // A start inside the first 4 KiB of slot 3's texture: stale too.
        assert_eq!(spans.note(4, at + 0x800, at + 0x1800, true), [3]);
        // And the other way: a texture that starts just before one.
        assert_eq!(spans.note(5, at + 0x1800, at + 0x4800, true), [2]);
        let mut left = spans.slots_in(0, u64::MAX);
        left.sort_unstable();
        assert_eq!(left, [4, 5]);
        // Exactly 4 KiB apart: both there.
        assert!(spans.note(6, at + 0x2800, at + 0x3800, true).is_empty());
        // A draw's view that clashes is left out, and nothing is stale.
        assert!(spans.note(8, at + 0x900, at + 0x2900, false).is_empty());
        assert_eq!(spans.by_slot.get(&8), None);
        assert_eq!(spans.by_slot.len(), 3);
    }

    /// Separate small linear textures can share one 4 KiB page: bounded by
    /// their footprints ([`stale_by_footprint`]), they keep their slots,
    /// and a view that overlaps one of them still replaces it
    /// (nightmarecatt/VIctory-NVIDIA e308469a).
    #[test]
    fn packed_linear_textures_keep_their_slots() {
        let mut spans = Spans::default();
        let at = 0x5_81b3_9400u64;
        let first_end = at + 0x100;
        let second = at + 0x600;
        let second_end = second + 0x100;
        assert!(spans.note(1, at, first_end, true).is_empty());
        assert!(spans.note(2, second, second_end, true).is_empty());
        assert!(spans.note(3, at, first_end, true).is_empty());
        let mut first = spans.slots_in(at, first_end);
        first.sort_unstable();
        assert_eq!(first, [1, 3]);
        assert_eq!(spans.slots_in(second, second_end), [2]);
        assert_eq!(spans.note(4, second, second_end + 0x100, true), [2]);
        let mut first = spans.slots_in(at, first_end);
        first.sort_unstable();
        assert_eq!(first, [1, 3]);
    }

    /// The head test bounded by footprints against the plain 4 KiB one.
    #[test]
    fn head_clashes_bounded_by_footprints() {
        let mut by_start = std::collections::BTreeMap::new();
        by_start.insert(0x1000u64, (0x1100u64, std::collections::BTreeSet::new()));
        by_start.insert(0x1600u64, (0x1700u64, std::collections::BTreeSet::new()));
        by_start.insert(0x8000u64, (0x10000u64, std::collections::BTreeSet::new()));
        // Plain: everything within 4 KiB of the start.
        assert_eq!(head_clashes(&by_start, 0x1600, 0x1700, false), [0x1000, 0x1600]);
        // Bounded: only what it overlaps.
        assert_eq!(head_clashes(&by_start, 0x1600, 0x1700, true), [0x1600]);
        assert_eq!(head_clashes(&by_start, 0x1080, 0x1680, true), [0x1000, 0x1600]);
        // A view 2 KiB into a large texture overlaps it, as before.
        assert_eq!(head_clashes(&by_start, 0x8800, 0x9000, true), [0x8000]);
        // One that ends where an older one starts does not reach it.
        assert!(head_clashes(&by_start, 0x7f00, 0x8000, true).is_empty());
        assert_eq!(head_clashes(&by_start, 0x7f00, 0x8000, false), [0x8000]);
    }

    /// A slot written with another texture leaves its old span; the same
    /// view written again changes nothing.
    #[test]
    fn a_slot_rewritten_moves_to_its_new_span() {
        let mut spans = Spans::default();
        assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
        assert!(spans.note(2, 0x12000, 0x3e000, true).is_empty());
        assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
        assert_eq!(spans.slots_in(0x10000, 0x10001), [1]);
        // Slot 1 now views a texture far away.
        assert!(spans.note(1, 0x90000, 0x91000, true).is_empty());
        assert_eq!(spans.slots_in(0x10000, 0x10001), [] as [u32; 0]);
        assert_eq!(spans.slots_in(0x12000, 0x12001), [2]);
        assert_eq!(spans.slots_in(0x90000, 0x90001), [1]);
        spans.forget(1);
        spans.forget(2);
        assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
    }

    /// Memory the runtime maps, unmaps or writes names the textures that
    /// are there: among packed neighbours the one whose held levels the
    /// range lies in (it ends where the next one starts), and the ones
    /// that start inside the range.
    #[test]
    fn memory_changed_under_packed_neighbours_names_the_ones_there() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
        // Inside the first one's held levels.
        assert_eq!(spans.slots_in(at + 0x1000, at + 0x2000), [1]);
        // Inside the second's: not the first, which ends where it starts.
        assert_eq!(spans.slots_in(at + 0x3000, at + 0x4000), [2]);
        // Past the last start: the last one.
        assert_eq!(spans.slots_in(at + 0x20000, at + 0x21000), [3]);
        // A range over all of them.
        assert_eq!(spans.slots_in(at, at + 0x8000), [1, 2, 3]);
        // Past the end of all: none.
        assert_eq!(spans.slots_in(at + 0x32000, at + 0x33000), [] as [u32; 0]);
    }

    /// A write names the textures that hold its bytes: the one that
    /// starts where the write starts, not the neighbour before it, whose
    /// held levels end there.
    #[test]
    fn a_write_at_the_start_of_a_packed_texture_names_it_alone() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
        // A request that fills the second texture's held levels.
        assert_eq!(spans.slots_in(at + 0x2000, at + 0x6000), [1, 2]);
        assert_eq!(spans.slots_holding(at + 0x2000, at + 0x6000), [2]);
        // From inside the first one's held levels on: both.
        assert_eq!(spans.slots_holding(at + 0x1000, at + 0x3000), [1, 2]);
        // A whole 64 KiB page: every texture that starts in it.
        assert_eq!(spans.slots_holding(at, at + 0x10000), [1, 2, 3]);
        // Past the last start, the last one; past all, or no bytes, none.
        assert_eq!(spans.slots_holding(at + 0x20000, at + 0x21000), [3]);
        assert_eq!(spans.slots_holding(at + 0x32000, at + 0x33000), [] as [u32; 0]);
        assert_eq!(spans.slots_holding(at + 0x2000, at + 0x2000), [] as [u32; 0]);
    }

    /// A write behind the guards' back under a placed texture: a slot
    /// waiting for its first upload is left alone, one uploaded before is
    /// counted, and made due two frames on when that is asked for. (The
    /// ranges are handed over here, not through the list all heaps share.)
    #[test]
    fn a_page_write_makes_an_uploaded_texture_slot_due_when_asked() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        // 64x64 BC7, one mip, at an address no test and no title uses.
        let at = 0x7fed_0000_0000u64;
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
        let view = View::Placed(false, [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc);
        assert!(heap.note_buffer(1, Some(&view), false).is_empty());
        let written = [(at, at + 0x1000)];
        // Waiting for its first upload: held, not uploaded, nothing done.
        assert_eq!(heap.slots_written_under(&written, 50, true), [1, 0, 0]);
        let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 1);
        heap.texture_slot_done(1, write, None);
        assert_eq!(slots(u64::MAX), []);
        // Uploaded and out of the queue. Memory elsewhere: nothing.
        assert_eq!(heap.slots_written_under(&[(at + 0x10_0000, at + 0x10_1000)], 60, true), [0, 0, 0]);
        // Under it, counted only: it stays out of the queue.
        assert_eq!(heap.slots_written_under(&written, 60, false), [1, 1, 0]);
        assert_eq!(slots(u64::MAX), []);
        // Under it, asked for: due two frames on, not before.
        assert_eq!(heap.slots_written_under(&written, 60, true), [1, 1, 1]);
        assert_eq!(slots(61), []);
        assert_eq!(slots(62), [1]);
    }

    /// `VICTORY_STALE_TEXTURES=0`: nothing is ever stale, and a view that
    /// overlaps others is left out of the spans, as before.
    #[test]
    fn never_stale_leaves_overlapping_views_out() {
        let mut spans = Spans { rule: Rule::Never, ..Default::default() };
        assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(2, 0x2000, 0x4000, true).is_empty());
        assert!(spans.note(3, 0x1000, 0x2000, true).is_empty());
        assert_eq!(spans.slots_in(0, u64::MAX), [1]);
    }

    /// The rule until run 188 (`VICTORY_STALE_TEXTURES=overlap`): a view
    /// written over memory that older views describe otherwise makes
    /// those stale; views of the same span are one texture's.
    #[test]
    fn a_newer_view_of_other_memory_makes_the_older_stale() {
        let mut spans = Spans { rule: Rule::Overlap, ..Default::default() };
        // Three textures side by side, the first in two slots.
        assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(3, 0x3000, 0x4000, true).is_empty());
        assert!(spans.note(4, 0x8000, 0x9000, true).is_empty());
        // The same slot written with the same span again: nothing changes.
        assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
        assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
        assert_eq!(spans.slots_in(0x4000, 0x8000), [] as [u32; 0]);
        // A draw makes a slot whose view overlaps them: left out, nothing stale.
        assert!(spans.note(9, 0x2000, 0x3800, false).is_empty());
        assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
        // The title writes a texture over the end of the first and all of
        // the second: their three slots are stale.
        let mut stale = spans.note(5, 0x2000, 0x4000, true);
        stale.sort_unstable();
        assert_eq!(stale, [1, 2, 3]);
        assert_eq!(spans.slots_in(0, u64::MAX), [5, 4]);
        // Another start in the same memory: stale in turn. Another length
        // from the same start too.
        assert_eq!(spans.note(6, 0x2800, 0x3000, true), [5]);
        assert_eq!(spans.note(7, 0x2800, 0x2c00, true), [6]);
        // A slot that moves to another texture leaves its span behind.
        assert!(spans.note(7, 0x8000, 0x9000, true).is_empty());
        assert_eq!(spans.slots_in(0x2800, 0x2c00), [] as [u32; 0]);
        assert_eq!(spans.slots_in(0x8000, 0x8001), [4, 7]);
        spans.forget(4);
        spans.forget(7);
        assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
    }

    /// Memory the runtime maps under a slot's texture makes the slot due
    /// again from the next frame; a stale slot leaves the queue.
    #[test]
    fn remapped_memory_makes_its_texture_slots_due() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        // 64x64 BC7, one mip, at an address no test and no title uses.
        let at = 0x7fee_0000_0000u64;
        let view = |address: u64, width: u32| {
            let mut desc = [0u32; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        let len = crate::resource::placed_bytes(&[3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0]).unwrap();
        assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
        let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 1);
        heap.texture_slot_done(1, write, None);
        assert_eq!(slots(u64::MAX), []);
        // Memory elsewhere: nothing. Under the texture: due from the next frame.
        remapped((at + 2 * len) as usize, 0x1000);
        remapped(at as usize, 0x1000);
        assert_eq!(heap.texture_slots_remapped(50), 1);
        assert_eq!(slots(50), []);
        assert_eq!(slots(51), [1]);
        // A wider texture written at the same address: slot 1 is stale.
        assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
        assert_eq!(slots(u64::MAX), [2]);
    }

    /// A write of no placed texture view forgets the slot in the spans
    /// whether it goes by their lock or not (`spans_quick`): slots that are
    /// in them stay marked, also one another's view made stale.
    #[test]
    fn writes_of_other_views_leave_the_spans_as_under_their_lock() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let marked = |slot: u32| heap.spanned.all(|_| true).contains(&slot);
        let at = 0x7fed_0000_0000u64;
        let view = |address: u64, width: u32| {
            let mut desc = [0u32; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
        assert!(marked(1) && !marked(2));
        // Slot 1 made stale by slot 2: out of `by_slot`, still in `first`.
        assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
        assert!(marked(1) && marked(2));
        assert!(heap.placed.lock().unwrap().first.contains_key(&1));
        // Written with no view: forgotten, under the lock, and unmarked.
        assert!(heap.note_buffer(1, None, false).is_empty());
        assert!(!marked(1) && !heap.placed.lock().unwrap().first.contains_key(&1));
        // A slot never in the spans: nothing there to change.
        assert!(heap.note_buffer(3, None, false).is_empty());
        assert!(heap.note_buffer(2, None, false).is_empty());
        let spans = heap.placed.lock().unwrap();
        assert!(spans.by_slot.is_empty() && spans.by_start.is_empty() && spans.first.is_empty());
        assert!(heap.spanned.all(|_| true).is_empty());
    }

    #[test]
    fn a_set_of_slots_holds_what_was_put_in() {
        let set = Slots::new(200);
        for slot in [199, 0, 64, 63, 130, 64] {
            set.put(slot);
        }
        assert_eq!(set.all(|_| true), [0, 63, 64, 130, 199]);
        assert_eq!(set.all(|slot| slot % 2 == 0), [0, 64, 130]);
        assert!(set.remove(64) && !set.remove(64) && !set.remove(5));
        assert_eq!(set.take(), [0, 63, 130, 199]);
        assert!(set.take().is_empty());
    }

    /// A slot a draw read through a table leaves the queue; the title's
    /// next write of it waits for its draw, and is due after the grace
    /// frames if none reads it.
    #[test]
    fn slots_read_through_tables_leave_the_texture_queue() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let frame = 100;
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        let texture = View::Placed(false, [3, 0, 0, 0, 4, 0, 4, 0x1_0001, 28, 1, 0, 0x105, 0, 0], [0; 16]);
        assert!(is_texture_view(&texture));
        heap.queue_texture(2, true, false, frame);
        heap.queue_texture(3, true, false, frame);
        assert_eq!(slots(frame), [3, 2]);
        heap.tabled_in(3, true, frame);
        assert_eq!(slots(frame), [2]);
        // Made in place by the draw that read it: still out.
        heap.queue_texture(3, true, true, frame);
        assert_eq!(slots(frame), [2]);
        // Written again in the next frame: due once the grace frames have
        // passed without a draw that reads it.
        heap.queue_texture(3, true, false, frame + 1);
        assert_eq!(slots(frame + TABLED_GRACE), [2]);
        assert_eq!(slots(frame + 1 + TABLED_GRACE), [3, 2]);
        // The draw comes after all: out again.
        heap.tabled_in(3, true, frame + 1);
        assert_eq!(slots(u64::MAX), [2]);
        // A slot of a table no draw read stays queued; its next write waits.
        heap.tabled_in(2, false, frame + 1);
        assert_eq!(slots(frame + 1), [2]);
        heap.queue_texture(2, true, false, frame + 2);
        assert_eq!(slots(frame + 2), []);
        // Long after the last table, a write is due at once.
        heap.queue_texture(2, true, false, frame + 3 + TABLED_FRAMES);
        assert_eq!(slots(frame + 3 + TABLED_FRAMES), [2]);
    }

    #[test]
    fn taken_finds_runs_a_word_at_a_time_as_a_slot_at_a_time() {
        // Against the slot-at-a-time search, on patterns across word ends.
        let len = 300;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for round in 0..400 {
            let mut taken = Taken::new(len);
            let mut plain = vec![false; len];
            for _ in 0..(round % 40) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let from = (seed % len as u64) as usize;
                let to = (from + (seed >> 32) as usize % 90).min(len);
                let on = seed & 1 == 0;
                let changed = plain[from..to].iter().filter(|&&t| t != on).count();
                assert_eq!(taken.set(from, to, on), changed);
                plain[from..to].fill(on);
            }
            for at in 0..len {
                assert_eq!(taken.get(at), Some(plain[at]));
            }
            assert_eq!(taken.get(len), None);
            for (from, to) in [(0, len), (37, len), (64, 200), (5, 6), (130, 129), (250, 400)] {
                for n in [1, 2, 63, 64, 65, 128, 200] {
                    let want = (from..to.min(len).max(from))
                        .filter(|&s| s + n <= to.min(len))
                        .find(|&s| plain[s..s + n].iter().all(|&t| !t));
                    assert_eq!(taken.find(from, to, n), want, "round {round} [{from}, {to}) n {n}");
                }
            }
        }
    }

    #[test]
    fn dynamic_slots_are_held_until_released() {
        let Some(heap) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let a = heap.dynamic(heap.dynamic - 100).unwrap();
        let b = heap.dynamic(60).unwrap();
        assert_eq!((a, b), (4, 4 + heap.dynamic - 100));
        // 40 left at the end: 50 do not fit until something is given back.
        assert_eq!(heap.dynamic(50), None);
        heap.release(a, 50);
        assert_eq!(heap.dynamic(50), Some(4));
        assert_eq!(heap.dynamic(40), Some(4 + heap.dynamic - 40));
    }

    #[test]
    fn dynamic_search_can_find_a_run_across_the_cursor() {
        let Some(heap) = HostHeap::new(false, 4) else {
            eprintln!("no host descriptor heap; skipped");
            return;
        };
        let first = heap.dynamic(1).unwrap();
        let left = heap.dynamic(2).unwrap();
        let right = heap.dynamic(2).unwrap();
        let rest = heap.dynamic(heap.dynamic - 5).unwrap();
        assert_eq!((first, left, right, rest), (4, 5, 7, 9));

        // Reallocating the left half puts the cursor back in the middle.
        heap.release(left, 2);
        assert_eq!(heap.dynamic(2), Some(left));
        heap.release(left, 2);
        heap.release(right, 2);
        assert_eq!(heap.dynamic(4), Some(left));
        assert_eq!(heap.dynamic(1), None);

        // A free slot at each physical end does not form a two-slot range.
        heap.release(first, 1);
        let last = first + heap.dynamic - 1;
        heap.release(last, 1);
        assert_eq!(heap.dynamic(2), None);
    }

    #[test]
    fn tables_out_of_blocks_give_every_slot_back() {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(heap) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let all = heap.free.load(Relaxed);
        // Thirty tables of 30 on one thread: 17 fit a block (two slots of it
        // go back when the 18th does not), 13 the next.
        let tables: Vec<u32> = (0..30).map(|_| heap.out_of_block(30).unwrap()).collect();
        assert_eq!(&tables[..3], &[0, 30, 60], "handed out in a row");
        assert_eq!(tables[17], BLOCK, "the next block");
        assert_eq!(all - heap.free.load(Relaxed), 17 * 30 + BLOCK);
        assert_eq!(heap.idle.load(Relaxed), BLOCK - 13 * 30);
        // Given back as the list's tables, the block's unused slots stay
        // taken until it is given up.
        heap.release_all(tables.iter().map(|&t| (heap.count + t, 30)));
        assert_eq!(all - heap.free.load(Relaxed), BLOCK - 13 * 30);
        heap.close_blocks();
        assert_eq!((heap.free.load(Relaxed), heap.idle.load(Relaxed)), (all, 0));
        // With fewer than one slot in BLOCK_ROOM free no block is taken.
        let most = heap.dynamic(heap.dynamic - heap.dynamic / BLOCK_ROOM + 1).unwrap();
        assert!(heap.out_of_block(10).is_some());
        assert_eq!(heap.idle.load(Relaxed), 0);
        heap.release(most, heap.dynamic - heap.dynamic / BLOCK_ROOM + 1);
    }

    #[test]
    fn blocks_hand_out_what_they_hold() {
        let mut block = (100, 100 + BLOCK);
        assert_eq!(hand_out(&mut block, 30), Some(100));
        assert_eq!(hand_out(&mut block, BLOCK - 30), Some(130));
        assert_eq!(hand_out(&mut block, 1), None);
        assert_eq!(block, (100 + BLOCK, 100 + BLOCK));
    }
}

/// What is known of a record a list's tables hold, in that recording of the
/// list ([`HostHeap::make_listed`]).
#[derive(Clone, Copy)]
pub(crate) struct Listed {
    pub(crate) kind: Option<victory_shader::native::ResourceType>,
    pub(crate) texture: bool,
    /// Read at this epoch of the list ([`crate::host::HostList::epoch`]) with
    /// this depth target tested: up to date; and whether it is that target's.
    pub(crate) ready: (u64, usize, bool),
    /// The title's slot last noted for it, and whether the draw read it.
    pub(crate) tabled: Option<(u32, bool)>,
}

struct ListView {
    /// The record it was made from (its key in [`ListViews::made`]).
    words: [u32; 3],
    view: View,
    /// Its descriptor's slot in [`ListViews`]; its raw twin's is the next.
    /// Twice its place in [`ListViews::views`].
    at: u32,
    twin: bool,
    kept: Kept,
    listed: Listed,
}

/// The descriptors a thread made for one recording of a list, by the record
/// they were made from, in a heap the card does not see.
///
/// The title's culling and lighting dispatches each bind a table of their own
/// that differs in one constant buffer, and the same thirty views beside it:
/// each was found, checked, made and brought up to date anew for every
/// dispatch, some 2,500 indirect dispatches in the one recording job the
/// frame waits for last (timeline waits-2: 24 of 65 ms). Here a list makes a
/// view once, as it makes a table once (`crate::draw::State::tables`), and
/// copies its descriptor.
struct ListViews {
    recording: u64,
    heap: ID3D12DescriptorHeap,
    step: usize,
    start: usize,
    /// The views made, by record: their place in [`ListViews::views`].
    made: std::collections::HashMap<[u32; 3], u32, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The views made, in the order they were made (a view's place is half
    /// its first slot, [`ListView::at`]).
    views: Vec<ListView>,
    /// Where the view of a record was last ([`hint`]): kept when the set is
    /// emptied, as a hint is checked against the view it names.
    hints: hint::Hints,
}

impl ListViews {
    const SLOTS: u32 = 8192;

    /// The view made of the record `words`: at `place` if that is the one
    /// (with [`listed_place`]; no lookup by the record then), else looked
    /// up by the record. The same view either way: a place holds the view
    /// of one record until the set is emptied, and the map names that place
    /// for that record.
    fn entry_of(&self, words: [u32; 3], place: u32) -> Option<&ListView> {
        let place = self.place_of(words, place)?;
        self.views.get(place as usize)
    }

    /// [`ListViews::entry_of`], to change.
    fn entry_of_mut(&mut self, words: [u32; 3], place: u32) -> Option<&mut ListView> {
        let place = self.place_of(words, place)?;
        self.views.get_mut(place as usize)
    }

    /// Where the view of `words` is ([`place_in`], by place with
    /// [`listed_place`]).
    fn place_of(&self, words: [u32; 3], place: u32) -> Option<u32> {
        place_in(&self.made, &self.views, words, place, listed_place())
    }

    /// The recordings a thread keeps views for with `VICTORY_LISTED_KEEP`.
    const KEEP: usize = 4;

    /// This thread's views for `recording`, first of `kept`: the ones it
    /// keeps for it, else the first emptied for it (with
    /// [`listed_keep`], the one used longest ago of up to [`Self::KEEP`]).
    /// `None` if no heap for them could be made.
    fn of(kept: &mut Vec<ListViews>, recording: u64) -> Option<&mut ListViews> {
        if kept.first().is_none_or(|v| v.recording != recording) {
            // Copies gathered from these views are written before they may
            // be emptied (`VICTORY_TABLE_COPY_ONE`).
            copies::flush();
            #[cfg(feature = "diagnostics")]
            listed_switch(recording);
        }
        // (Switched off: one, and the others' resources let go.)
        let most = if listed_keep() { Self::KEEP } else { 1 };
        if keep::bring_first(kept, recording, most, |v| v.recording, ListViews::new)? == keep::Found::Emptied {
            let views = &mut kept[0];
            views.recording = recording;
            views.made.clear();
            views.views.clear();
        }
        kept.first_mut()
    }

    fn new() -> Option<ListViews> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: Self::SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(ListViews {
                recording: 0,
                heap,
                step,
                start,
                made: Default::default(),
                views: Vec::new(),
                hints: hint::Hints::default(),
            })
        }
    }

    fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < Self::SLOTS && !windows::core::Interface::as_raw(&self.heap).is_null());
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

/// Where the view of `words` is among `views` (whose places `made` names by
/// record): with `by_place`, `place` if the view there is of `words`, else
/// (and without `by_place`) where `made` says.
fn place_in<S: std::hash::BuildHasher>(
    made: &std::collections::HashMap<[u32; 3], u32, S>,
    views: &[ListView],
    words: [u32; 3],
    place: u32,
    by_place: bool,
) -> Option<u32> {
    if by_place && views.get(place as usize).is_some_and(|v| v.words == words) {
        return Some(place);
    }
    made.get(&words).copied()
}

#[cfg(test)]
mod listed_place_tests {
    use super::{ListView, Listed, View, place_in};
    use std::collections::HashMap;

    /// A view made of `words` at `place`, as `make_listed` puts it in.
    fn made(words: [u32; 3], place: u32) -> ListView {
        ListView {
            words,
            view: View::Constant(0x1000 * u64::from(place), 256),
            at: 2 * place,
            twin: false,
            kept: None,
            listed: Listed { kind: None, texture: false, ready: (0, 0, false), tabled: None },
        }
    }

    /// A recording's views of `records`, filled as `make_listed` fills them.
    fn filled(records: &[[u32; 3]]) -> (HashMap<[u32; 3], u32>, Vec<ListView>) {
        let (mut map, mut views) = (HashMap::new(), Vec::new());
        for &words in records {
            let place = views.len() as u32;
            map.insert(words, place);
            views.push(made(words, place));
        }
        (map, views)
    }

    /// Records as the title's are: a tag, an entry index, a generation.
    fn records(n: u32) -> Vec<[u32; 3]> {
        (0..n).map(|i| [0x5649_4557, 1000 + 7 * i, i % 3]).collect()
    }

    #[test]
    fn a_view_is_found_at_its_place_as_by_its_record() {
        let all = records(200);
        let (map, views) = filled(&all);
        for (place, &words) in all.iter().enumerate() {
            let place = place as u32;
            let by_record = place_in(&map, &views, words, u32::MAX, false);
            assert_eq!(by_record, Some(place));
            assert_eq!(place_in(&map, &views, words, place, true), by_record);
            // (The place handed back is what the map says too.)
            assert_eq!(place_in(&map, &views, words, place, false), by_record);
        }
    }

    #[test]
    fn a_place_of_another_record_is_not_taken() {
        let all = records(50);
        let (map, views) = filled(&all);
        // A stale place (the set emptied and filled again in another order).
        for (place, &words) in all.iter().enumerate() {
            let wrong = ((place + 17) % all.len()) as u32;
            assert_eq!(place_in(&map, &views, words, wrong, true), Some(place as u32));
            // Past the end.
            assert_eq!(place_in(&map, &views, words, 10_000, true), Some(place as u32));
        }
        // A record not made: none, wherever the place points.
        let absent = [0x5649_4557, 3, 9];
        for place in [0, 5, 49, 50, u32::MAX] {
            assert_eq!(place_in(&map, &views, absent, place, true), None);
            assert_eq!(place_in(&map, &views, absent, place, false), None);
        }
    }

    #[test]
    fn emptied_and_filled_again_the_places_follow_the_new_order() {
        let first = records(30);
        let (_, old_views) = filled(&first);
        let mut again = first.clone();
        again.reverse();
        let (map, views) = filled(&again);
        for (old_place, &words) in first.iter().enumerate() {
            // The old place still names a view, of another record now.
            assert_ne!(views[old_place].words, words);
            let now = place_in(&map, &views, words, old_place as u32, true);
            assert_eq!(now, map.get(&words).copied());
            assert_eq!(views[now.unwrap() as usize].words, words);
        }
        assert_eq!(old_views.len(), views.len());
    }
}

thread_local! {
    /// Whether this thread is in [`HostHeap::mirror_for_pass`].
    static FOR_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// The views of the recording this thread made views for last, first
    /// (with [`listed_keep`], of the ones before it too).
    static LIST_VIEWS: std::cell::RefCell<Vec<ListViews>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The view the record `words` names, as this thread made it for `recording`
/// (`place`: where [`HostHeap::make_listed`] said it is, [`listed_place`]).
pub(crate) fn listed_view(recording: u64, words: [u32; 3], place: u32) -> Option<View> {
    LIST_VIEWS.with(|views| {
        let views = views.borrow();
        let views = views.iter().find(|v| v.recording == recording)?;
        views.entry_of(words, place).map(|m| m.view.clone())
    })
}

/// Notes what is known of the record `words` in `recording` (`place`: as
/// for [`listed_view`]).
pub(crate) fn note_listed(recording: u64, words: [u32; 3], place: u32, listed: Listed) {
    LIST_VIEWS.with(|views| {
        if let Some(views) = views.borrow_mut().iter_mut().find(|v| v.recording == recording)
            && let Some(made) = views.entry_of_mut(words, place)
        {
            made.listed = listed;
        }
    });
}

/// Whether a view a list's tables hold is looked up by its record once a
/// slot, not up to three times, and found again by its place after that
/// (`VICTORY_LISTED_PLACE=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs).
///
/// [`HostHeap::make_listed`] asked the thread's map of the recording's
/// views ([`ListViews`]) whether it held the record, then (a view made)
/// put it in, then took it out again: two lookups for each of some 62,000
/// slots a frame copied from a view made before, three for each made.
/// After it, a table entry the draw reads looked the record up again for
/// its view ([`listed_view`]), and again to note what it found
/// ([`note_listed`]). Each lookup hashes the record's twelve bytes (a
/// byte a round with `crate::host::AddressHash` as it is by default) and
/// compares the record in the map: on the title's recording threads, which
/// set the frame, the body of `make_listed` (its `LIST_VIEWS` closure) was
/// 5.6 % of the samples by itself and the arrays' hashing 1.5 % (1 Dec).
///
/// With it the record is looked up once a slot (once more to put in a view
/// made), and the view's place, where it stands in the order the
/// recording's views were made, is handed back with what is known of it:
/// the view and the note are found there without a lookup.
///
/// The same views, slots and copies: a place holds the view of one record
/// from when it is made until the recording's set is emptied, and the map
/// names that place for that record (both are filled together, and emptied
/// together). The view at a place is taken only if it is of the same record
/// in the same recording's set; else (the set was emptied and filled again
/// in between, which nothing does today) it is looked up by its record as
/// before.
pub(crate) fn listed_place() -> bool {
    crate::asked!("VICTORY_LISTED_PLACE")
}

/// Whether [`HostHeap::make_listed`] answers a constant buffer view's record
/// by its words, before this thread's views of the recording are looked at
/// (`VICTORY_LISTED_CONSTANTS=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs).
///
/// Tables are made afresh because they hold a constant buffer view (some
/// 34,000 a frame, docs/bindless-cbv.md), and `State::tables` asks
/// `make_listed` first for every slot of one, the constant buffer view's
/// too. Such a view is never kept among a recording's views (its bytes are
/// copied for each draw), so the answer for it was always none, but only
/// after the thread's set was found ([`ListViews::of`], with its switches
/// read), the record's twelve bytes hashed and missed in the map (a byte a
/// round with `crate::host::AddressHash`), and the view read from the
/// record (`descriptor::view_at`) to see what it was. On the recording
/// threads, which set the frame, `core::array::hash` was 0.8 % of their
/// samples under `make_listed`, `ListViews::of` 0.6 %, `view_at` 1.0 %
/// (1 Dec): the constant buffer views' part of those is left out.
///
/// The record says it by its kind bits alone (`descriptor::names_constant`):
/// a record of that kind is always a [`View::Constant`] (`view_at`), and
/// `make_listed` made none of those, so the answer is the same: none, and
/// the slot is made as a constant buffer view by the caller as before. What
/// is left out writes no slot: the set for a new recording is found (and
/// what was gathered before it written) by the next slot that is not a
/// constant's, before any view of the set is copied; constant buffer views
/// are made in their slots directly, never gathered.
pub(crate) fn listed_constants() -> bool {
    crate::asked!("VICTORY_LISTED_CONSTANTS")
}

/// Whether a thread keeps the views it made for the last four recordings
/// of lists it recorded into, not only the last one (`VICTORY_LISTED_KEEP=1`;
/// off by default; with `VICTORY_AB` naming it, on and off while the title
/// runs).
///
/// A thread's views ([`ListViews`], [`HostHeap::make_listed`]) were emptied
/// whenever it made one for another recording than the last: a thread that
/// records into two lists in turn made every view of each again at each
/// turn (a buffer view: its host copy found, its home looked up, two views
/// created; `buffer_srv` and `make_listed` were 14 % of the title's
/// recording threads' samples, CHANGES.md "CPU list, first round").
/// Kept, a recording that comes back finds the views it made itself.
///
/// The same as before for what the card sees: a view is still only ever
/// copied into slots of the recording that made it, from the record words
/// it was made from, as one recording that is not interrupted reuses its
/// views now. What differs is how long such a view may stand: from its
/// first use in the recording to the recording's last, with other
/// recordings between (before: without). A host copy replaced or a texture
/// given more levels in between is seen by the recording's next draws the
/// way it is seen now when the change falls inside one recording's run.
/// The heaps and the resources the views hold (`Kept`) stay until the
/// thread needs the room for another recording, or the switch is off
/// again. Whether threads switch recordings at all is on the frame line
/// ([`listed_line`]: switches, and returns to one of the last four, counted
/// with the switch off too).
fn listed_keep() -> bool {
    crate::asked!("VICTORY_LISTED_KEEP")
}

/// Since the last frame line: views a thread made for a recording, views
/// copied from those, switches of a thread to another recording, those back
/// to one of its last [`ListViews::KEEP`], and views made that the thread
/// had made already in an earlier recording of the same frame (what a cache
/// across recordings would save).
#[cfg(feature = "diagnostics")]
static LISTED: [crate::striped::Striped; 5] = [const { crate::striped::Striped::new() }; 5];

#[cfg(feature = "diagnostics")]
thread_local! {
    /// The last recordings this thread made views for, newest first.
    static RECENT: std::cell::Cell<[u64; ListViews::KEEP]> = const { std::cell::Cell::new([0; ListViews::KEEP]) };
    /// The frame, and the records this thread made views of in it.
    static MADE_IN_FRAME: std::cell::RefCell<(u64, std::collections::HashSet<[u32; 3], std::hash::BuildHasherDefault<crate::host::AddressHash>>)> =
        std::cell::RefCell::new((u64::MAX, Default::default()));
}

/// Counts a switch of this thread to `recording` ([`LISTED`]).
#[cfg(feature = "diagnostics")]
fn listed_switch(recording: u64) {
    LISTED[2].add(1);
    let mut recent = RECENT.get();
    if let Some(at) = recent.iter().position(|&r| r == recording) {
        LISTED[3].add(1);
        recent[..=at].rotate_right(1);
    } else {
        recent.rotate_right(1);
        recent[0] = recording;
    }
    RECENT.set(recent);
}

/// Diagnostics: whether [`listed_made`] counts the views a thread made again
/// in a frame (`VICTORY_LISTED_AGAIN=1`; off by default). It keeps a set of
/// every view each thread made in the frame: on the title's recording
/// threads, which set the frame, that was about 2% of their time (profiles
/// of 2026-11-29, `HashSet<[u32; 3]>::insert` under `make_listed`), and the
/// merge of CPU-WORK-2 ran 0.5 fps slower at its defaults.
#[cfg(feature = "diagnostics")]
fn listed_again() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_LISTED_AGAIN"))
}

/// Counts a view this thread made of `words` ([`LISTED`]).
#[cfg(feature = "diagnostics")]
fn listed_made(words: [u32; 3]) {
    LISTED[0].add(1);
    if !listed_again() {
        return;
    }
    let frame = crate::frame::current();
    MADE_IN_FRAME.with_borrow_mut(|(at, made)| {
        if *at != frame {
            *at = frame;
            made.clear();
        }
        if !made.insert(words) {
            LISTED[4].add(1);
        }
    });
}

/// For the frame-rate line (`split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn listed_line(frames: f64) {
    let [made, copied, switches, back, again] = std::array::from_fn(|i| LISTED[i].take() as f64 / frames);
    if made + copied == 0.0 {
        return;
    }
    hint::line(frames, copied);
    tracing::info!(
        "views of lists' tables per frame (VICTORY_LIST_VIEWS): {made:.0} made, {copied:.0} copied into tables; {switches:.0} \
         switches of a thread to another recording, {back:.0} back to one of its last four (VICTORY_LISTED_KEEP {}: kept for them); \
         {again:.0} made that the thread had made in an earlier recording of the frame (counted with VICTORY_LISTED_AGAIN=1)",
        if listed_keep() { "on" } else { "off" }
    );
}

/// Whether a list makes a view its tables hold once (`VICTORY_LIST_VIEWS=0`:
/// for every table).
pub(crate) fn list_views() -> bool {
    crate::toggled!("VICTORY_LIST_VIEWS")
}

/// Whether the host list that records a draw holds what the views of its
/// tables made by [`HostHeap::make_listed`] show, instead of their dynamic
/// slots (`VICTORY_LIST_HOLDS=1`; off by default; also by `VICTORY_AB`). A
/// slot held a reference to its resource, and almost every look found the
/// slot (given back and taken again since) holding another: a reference
/// taken (an atomic on a line every recording thread writes, for the
/// resources they all view), the old one put on the shared queue of what
/// is let go, and the reaper thread dropping it later; for each of about
/// 71,000 looks a frame, on the threads the frame waits for. The list keeps
/// each resource once ([`crate::host::HostList::keep`]) until it is reset,
/// which waits as long after it ran as a resource let go does
/// ([`crate::host::retire_resource`]); the dynamic slots it gave back
/// before that are only read by its own submission.
pub(crate) fn list_holds() -> bool {
    crate::asked!("VICTORY_LIST_HOLDS")
}

/// Whether the host list recording a draw holds what its tables' listed
/// views show, as with [`list_holds`] (which it implies), and the recording
/// thread remembers which resources it had that list keep, so that each is
/// asked of the list once (`VICTORY_KEEP_BY_LIST=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs; read once a
/// table). With [`list_holds`] alone every slot asked the list
/// ([`crate::host::HostList::keep`]: the lock of its deferred work and a
/// look in its set), for the same few resources most of the time.
///
/// What a thread remembers is for one list and one epoch of it
/// ([`crate::host::HostList::epoch`], a number of its own, taken anew at
/// every reset and every change of the list's: never the same for two
/// lists or two resets): a resource remembered under it is in the list's
/// set until the list is reset, and the list keeps it till then. When the
/// epoch moves the thread asks the list again, which keeps each resource
/// once whatever the thread remembers.
///
/// From ReZOnGithub/VIctory-lap 1641cb6 (ReZ, 28 Nov; `VICTORY_KEEP_BY_LIST`,
/// on there; GPL-3.0), measured in another fork (runs d65, by turns
/// of 4 s on an RTX 4060 Ti + Ryzen 5 7600X: the frame -1.33 and -0.51 ms;
/// `keep_ref` had been 5.4 % of the list threads' samples); part 3's #12.
/// This tree had the list's half already ([`list_holds`], measured -0.53 and
/// -0.34 +- 0.5 ms here): what is new is the thread's memory. Unlike
/// VIctory-lap's, the slot is still emptied ([`HostHeap::keep`] of none) as
/// with [`list_holds`]: what a dynamic slot keeps is read by others (levels
/// on demand look for the slots that show a texture, `slots_showing`).
pub(crate) fn keep_by_list() -> bool {
    crate::asked!("VICTORY_KEEP_BY_LIST")
}

/// [`keep_by_list`]: `list` keeps `resource`, asked of the list only if this
/// thread did not have it kept under the list's epoch already.
fn keep_by(list: &crate::host::HostList, resource: &ID3D12Resource) {
    thread_local! {
        /// (The list's address, its epoch), and the resources this thread
        /// had it keep under them, by address.
        static SEEN: std::cell::RefCell<((usize, u64), std::collections::HashSet<usize>)> =
            std::cell::RefCell::new(((0, 0), std::collections::HashSet::new()));
    }
    let key = (std::ptr::from_ref(list) as usize, list.epoch());
    let raw = windows::core::Interface::as_raw(resource) as usize;
    if SEEN.with_borrow_mut(|seen| first_kept(seen, key, raw)) {
        list.keep(resource);
    }
}

/// [`keep_by`]'s memory (`seen`: the list and epoch it is of, and the
/// resources): whether `raw` is new under `key`, now remembered. What was
/// remembered under another key is forgotten.
fn first_kept(seen: &mut ((usize, u64), std::collections::HashSet<usize>), key: (usize, u64), raw: usize) -> bool {
    if seen.0 != key {
        seen.0 = key;
        seen.1.clear();
    }
    seen.1.insert(raw)
}

#[cfg(test)]
mod keep_by_list_tests {
    use super::first_kept;

    #[test]
    fn a_resource_is_asked_of_its_list_once_an_epoch() {
        let mut seen = ((0, 0), std::collections::HashSet::new());
        assert!(first_kept(&mut seen, (0x1000, 7), 0xa0));
        assert!(!first_kept(&mut seen, (0x1000, 7), 0xa0));
        assert!(first_kept(&mut seen, (0x1000, 7), 0xb0));
        // The epoch moved (a reset, or a change in the list): asked again.
        assert!(first_kept(&mut seen, (0x1000, 8), 0xa0));
        // Another list: asked again, and the first one's forgotten.
        assert!(first_kept(&mut seen, (0x2000, 8), 0xa0));
        assert!(first_kept(&mut seen, (0x1000, 8), 0xa0));
    }
}

/// Whether a thread keeps the views it made for lists' tables from one
/// recording to the next, each with a stamp of what it was made from, and
/// copies one again only while that stamp holds (`VICTORY_VIEW_STAMPS=1`;
/// off by default; with `VICTORY_AB` naming it, on and off while the title
/// runs: switched off, a thread lets its views go at its next view).
///
/// `VICTORY_LISTED_KEEP` keeps a recording's own views; a view a thread
/// made for one recording was made again for the next (a buffer view: its
/// host copy found, its home looked up, two views created; `buffer_srv` and
/// `make_listed` were 14 % of the title's recording threads' samples,
/// CHANGES.md "CPU list, first round"), and the frame line counts how many
/// it had made in an earlier recording of the same frame. Such a view is
/// not the same for every recording as it stands (docs/bind-audit.md, "A
/// cache of views across recordings"): it is made from the host copy
/// `shadow::find` gives for its range and the copy of its own bytes it may
/// have (`view_home`), or from a texture's host copy, its base level and
/// the first level of it with memory (`first_shown`), and any of these may
/// change in between.
///
/// So each view kept has a [`Stamp`] of exactly those, and is copied only
/// while the stamp holds; else it is made as before and kept anew:
/// - buffer views (of resources, and of memory): [`crate::shadow::views_moved`],
///   which every change of the tables `find` and `exact` answer from moves,
///   while it holds; when it moved, the two copies are looked up again
///   (with the code `buffer_srv` and `buffer_uav` look them up with) and
///   the view is the same if they are the same copies (by id: a copy let go
///   and another made never share one). A view is the same function of its
///   record and those two copies wherever it is made;
/// - texture views (of resources, and of textures placed in memory): the
///   host copy's serial (a copy let go, grown, evicted or made again is
///   another one; its base level and colour twin are its own) and, for a
///   copy made level by level, how often the first level a view may show
///   changed ([`crate::tiles::Tiled::shown_moves`]). Looked up as the old
///   path does: `made_copy` notes the use as `host_copy` does, and for a
///   placed texture `placed_texture` tells the texture the level the view
///   starts at before the copy is looked at.
///
/// A view of a resource the title released is not handed out: the record's
/// generation goes with the resource, so `view_at` finds no view for it and
/// nothing is looked up. The host resource a kept view names is held by the
/// entry (`Kept`), as `ListViews` holds it, so it lives while the
/// descriptor is kept; the slots a view is copied into take their own
/// reference (`keep_ref`). Every stamp is read before the view is made; the
/// tables' counts move under the writer's lock of the table (which the
/// lookups take) and the first level's after its change, so a change made
/// while a view is made moves the stamp it is kept with. A buffer view's
/// copies are the ones its make noted ([`MADE_ON`]), not looked up apart.
///
/// Left on the old path (made, not kept): a view whose texture had no host
/// copy yet before it was made (the make makes one: the next recording
/// keeps it), a buffer view whose own-bytes copy could not be had
/// (`view_home` then makes it on its buffer's copy), and every kind the
/// make path does not make (constant buffers, samplers: as before).
///
/// What it holds: per recording thread a heap the card does not see, of
/// [`StampedViews::MOST`] views and their raw twins (8,192 descriptors,
/// 256 KiB at 32 bytes each), and its table (some 100 bytes a view): no
/// slot of the heaps the card sees. Views no recording of the thread used
/// for [`stamped::AGE`] frames are let go, and when the heap is full the
/// ones of earlier frames; the resources they hold live that much longer
/// (a window or a texture is let go as idle only once nothing holds it).
/// Saves on the title's recording threads, inside its list calls.
fn view_stamps() -> bool {
    crate::asked!("VICTORY_VIEW_STAMPS")
}

/// What a view kept across recordings was made from ([`view_stamps`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    /// A buffer view: [`crate::shadow::views_moved`] when its copies were
    /// last found, and the copy found for its range and the one it is made
    /// on ([`Copies`]), by [`crate::shadow::Shadow::id`].
    Buffer { moved: u64, found: u64, home: u64 },
    /// A texture view: the title texture, its host copy's serial, and for
    /// a copy made level by level [`crate::tiles::Tiled::shown_moves`].
    Texture { resource: usize, serial: u64, shown: u64 },
}

thread_local! {
    /// The copies ([`crate::shadow::Shadow::id`]) the last buffer view this
    /// thread made was found on and made on ([`srv_copies`]).
    static MADE_ON: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
    /// Set when a view this thread made since it was cleared lies on a copy
    /// a later make may not choose ([`view_home`]).
    static NOT_EXACT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The stamp of `view` before it is made: of a buffer view the count only
/// (its copies are known once made); `None` if it is not kept.
fn stamp_before(view: &View) -> Option<Stamp> {
    const BUFFER: u32 = 1;
    let buffer = || Stamp::Buffer { moved: crate::shadow::views_moved(), found: 0, home: 0 };
    match view {
        View::Shader(r, _) | View::Unordered(r, _, _) => {
            let this = *r as crate::object::This;
            if crate::resource::buffer_bytes(this).is_some() {
                Some(buffer())
            } else {
                texture_stamp(this)
            }
        }
        View::Placed(_, resource, _) if resource[0] == BUFFER => Some(buffer()),
        View::Placed(false, ..) => match placed_texture(view)? {
            View::Shader(texture, _) => texture_stamp(texture as crate::object::This),
            _ => None,
        },
        _ => None,
    }
}

/// [`Stamp::Texture`] of title texture `this`, if it has a host copy.
fn texture_stamp(this: crate::object::This) -> Option<Stamp> {
    let copy = crate::resource::made_copy(this)?;
    let shown = copy.tiled.as_ref().map_or(0, crate::tiles::Tiled::shown_moves);
    Some(Stamp::Texture { resource: this as usize, serial: copy.serial, shown })
}

/// The ids of the copies a buffer view `view` is found on and made on now
/// (as [`make_twinned`] finds them). With `VICTORY_CBV_IN_PLACE` a constant
/// buffer view is a raw view of its bytes, made from two copies the same way
/// ([`cbv::copies`]); far tables keep such views with a stamp ([`far`]).
fn buffer_copies(view: &View) -> Option<(u64, u64)> {
    const BUFFER: u32 = 1;
    if let &View::Constant(address, size) = view {
        return if cbv::on() { cbv::copies(address, size) } else { None };
    }
    let (found, home) = match view {
        View::Shader(r, Some(desc)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            srv_copies(data as u64, len, &srv_desc(desc))?
        }
        View::Unordered(r, _, Some(desc)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            uav_copies(data as u64, len, &uav_desc(desc))?
        }
        View::Placed(unordered, resource, desc) if resource[0] == BUFFER => {
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            if len == 0 {
                return None;
            }
            if *unordered {
                uav_copies(address, len, &uav_desc(words))?
            } else {
                srv_copies(address, len, &srv_desc(words))?
            }
        }
        _ => return None,
    };
    Some((found.id(), home.id()))
}

/// Whether the view `view` kept with `stamp` is the one the make path
/// makes now; a buffer view's stamp is renewed when its copies are found
/// the same again.
fn stamp_holds(view: &View, stamp: &mut Stamp, held: &mut stamped::Held) -> bool {
    use stamped::Held;
    match *stamp {
        Stamp::Buffer { moved, found, home } => {
            NOT_EXACT.set(false);
            let (holds, now) = stamped::copies_hold(moved, crate::shadow::views_moved(), (found, home), || {
                buffer_copies(view).filter(|_| !NOT_EXACT.get())
            });
            *held = holds;
            *stamp = Stamp::Buffer { moved: now, found, home };
            holds != Held::BufferMoved
        }
        Stamp::Texture { .. } => {
            let same = stamp_before(view) == Some(*stamp);
            if !same {
                *held = Held::TextureMoved;
            }
            same
        }
    }
}

/// A thread's views kept across recordings ([`view_stamps`]), in a heap
/// the card does not see: entry `i` at slots `2i` (the view) and `2i + 1`
/// (its raw twin, if it has one).
struct StampedViews {
    cache: stamped::Cache<[u32; 3], Stamp, (bool, Kept), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    heap: ID3D12DescriptorHeap,
    step: usize,
    start: usize,
}

impl StampedViews {
    /// The views a thread keeps.
    const MOST: u32 = 4096;

    fn new() -> Option<StampedViews> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2 * Self::MOST,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(StampedViews { cache: stamped::Cache::new(Self::MOST), heap, step, start })
        }
    }

    fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < 2 * Self::MOST && !windows::core::Interface::as_raw(&self.heap).is_null());
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for StampedViews {
    fn drop(&mut self) {
        STAMPED_HELD.fetch_sub(self.cache.len() as i64, std::sync::atomic::Ordering::Relaxed);
    }
}

thread_local! {
    /// This thread's views kept across recordings, once made.
    static STAMPED_VIEWS: std::cell::RefCell<Option<StampedViews>> = const { std::cell::RefCell::new(None) };
}

/// One descriptor from `from` to `to`, both in heaps the card does not see.
fn copy_one(to: D3D12_CPU_DESCRIPTOR_HANDLE, from: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    // SAFETY: slots of this thread's heaps.
    unsafe { host.device.CopyDescriptorsSimple(1, to, from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
}

/// [`make_twinned`] of `view`, the view the record `words` names, at `at`
/// with its raw twin at `twin` (a thread's slots for a recording,
/// [`ListViews`]); with [`view_stamps`], copied from the view this thread
/// kept of the record while its stamp holds, else made and kept (with
/// [`views_shared`], which comes first, the view kept for every thread).
/// Whether it was copied so.
fn make_stamped(
    view: &View,
    words: [u32; 3],
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<(Kept, bool)> {
    if views_shared() {
        return make_shared(view, words, at, twin);
    }
    // (Switched off: what was kept for every thread goes, once.)
    shared_let_go();
    if !view_stamps() {
        // Switched off: what was kept goes.
        STAMPED_VIEWS.with(|cell| {
            if cell.borrow().is_some() {
                cell.borrow_mut().take();
            }
        });
        return make_twinned(view, at, twin).map(|kept| (kept, false));
    }
    STAMPED_VIEWS.with(|cell| {
        let mut cell = cell.borrow_mut();
        if cell.is_none() {
            *cell = StampedViews::new();
        }
        let Some(views) = cell.as_mut() else {
            return make_twinned(view, at, twin).map(|kept| (kept, false));
        };
        #[cfg(feature = "diagnostics")]
        let had = views.cache.len() as i64;
        let frame = crate::frame::current();
        let mut held = stamped::Held::Same;
        let looked = views
            .cache
            .look(&words, frame, |stamp| stamp_holds(view, stamp, &mut held))
            .map(|(place, (twinned, kept))| (place, *twinned, kept.clone()));
        #[cfg(feature = "diagnostics")]
        STAMPED[stamped::counted(looked.as_ref().map(|_| ()).map_err(|&m| m), held)].add(1);
        if let Ok((place, twinned, kept)) = looked {
            copy_one(at, views.slot(2 * place));
            if twinned && let Some(twin) = twin {
                copy_one(twin, views.slot(2 * place + 1));
            }
            #[cfg(feature = "diagnostics")]
            STAMPED_HELD.fetch_add(views.cache.len() as i64 - had, std::sync::atomic::Ordering::Relaxed);
            return Some((kept, true));
        }
        MADE_ON.set(None);
        NOT_EXACT.set(false);
        let before = stamp_before(view);
        let kept = make_twinned(view, at, twin);
        let stamp = match before {
            Some(Stamp::Buffer { moved, .. }) => MADE_ON.take().map(|(found, home)| Stamp::Buffer { moved, found, home }),
            other => other,
        };
        let stamp = stamp.filter(|_| !NOT_EXACT.get());
        if let Some(made) = &kept {
            let twinned = twinned(view) && twin.is_some();
            let place = stamp.map(|stamp| views.cache.store(words, stamp, (twinned, made.clone()), frame));
            if let Some(Some(place)) = place {
                copy_one(views.slot(2 * place), at);
                if twinned && let Some(twin) = twin {
                    copy_one(views.slot(2 * place + 1), twin);
                }
            }
            #[cfg(feature = "diagnostics")]
            match place {
                None => STAMPED[6].add(1),
                Some(None) => STAMPED[7].add(1),
                Some(Some(_)) => {}
            }
        }
        #[cfg(feature = "diagnostics")]
        STAMPED_HELD.fetch_add(views.cache.len() as i64 - had, std::sync::atomic::Ordering::Relaxed);
        kept.map(|kept| (kept, false))
    })
}

/// Since the last frame line ([`view_stamps`], [`stamped::counted`]):
/// views copied with their stamp the same, copied after their copies were
/// found the same again; made because a buffer view's copies changed,
/// because a texture view's host copy or first level changed, because none
/// was kept, because the one kept was let go for room or age; made and not
/// kept (no host copy before, or on a copy another make may not choose),
/// not kept for want of room.
#[cfg(feature = "diagnostics")]
static STAMPED: [crate::striped::Striped; 8] = [const { crate::striped::Striped::new() }; 8];

/// Views kept by all threads now.
#[cfg(feature = "diagnostics")]
static STAMPED_HELD: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// For the frame-rate line (`split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn stamped_line(frames: f64) {
    by_resource::line(frames);
    far::line(frames);
    let [same, renewed, buffer, texture, missing, evicted, unkept, full] = std::array::from_fn(|i| STAMPED[i].take() as f64 / frames);
    if same + renewed + buffer + texture + missing + evicted == 0.0 {
        return;
    }
    tracing::info!(
        "views kept across recordings per frame (VICTORY_VIEW_STAMPS {}): {same:.0} copied, {renewed:.0} copied after their copies \
         were found the same; made: {buffer:.0} for a buffer view's copies changed, {texture:.0} for a texture's host copy or first \
         level changed, {missing:.0} none kept, {evicted:.0} let go for room or age; {unkept:.0} made and not kept, {full:.0} not kept \
         for room; {} kept now",
        if view_stamps() { "on" } else { "off" },
        STAMPED_HELD.load(std::sync::atomic::Ordering::Relaxed)
    );
}

/// Whether the views of lists' tables are kept for every recording thread
/// and from one frame to the next, each with the stamp of what it was made
/// from, and copied while that stamp holds (`VICTORY_VIEWS_SHARED=1`; off
/// by default; with `VICTORY_AB` naming it, on and off while the title
/// runs: switched off, what is kept is let go at the next view a thread
/// makes). Plan item D2; it comes before [`view_stamps`].
///
/// The title's recording threads make about 23,000 views of lists' tables
/// a frame (the listed line), each once a recording: a buffer view's host
/// copy found, its home looked up, and one or two views created by the
/// driver (`make_listed` 17.6 % of those threads' samples on 1 Dec, under
/// it `make_twinned` 8.2 %). Most are the same views every frame. Why
/// [`view_stamps`], which kept them per thread, could not pay, and how this
/// keeping differs, is in `shared`: one keeping for all threads, 65,536
/// views in 64 shards behind a lock each, room made one entry at a time.
///
/// Why a copied view is the one [`make_twinned`] would make now:
/// - The record names the view: an entry is keyed by the record's words,
///   and `make_listed` reads the view the words name first (`view_at`),
///   so a record of a released resource (its entry's generation moved)
///   finds no view and never looks here. The view kept is compared with
///   the one read as well: an entry's view at a generation never changes
///   (`descriptor::entries`), so this only guards.
/// - The view makes the same descriptor while its [`Stamp`] holds
///   ([`stamp_holds`]): every input of the make that can change while the
///   title runs is in it, as [`view_stamps`] says: for buffer views the
///   copies found for the range and made on ([`crate::shadow::views_moved`]
///   moves with every change of the tables `find` and `exact` answer from,
///   and when it moved the two copies are looked up again by id); for
///   texture views the host copy's serial (a copy let go, grown, evicted,
///   made small or made again is another one, and its base level and
///   colour twin are its own) and the count of changes of the first level
///   shown. A stamp is the same for every thread: counts and ids of shared
///   tables, read on the thread that made the view before it made it, so a
///   change while it was made moves it.
/// - One input is not in the stamp: with `VICTORY_SHOW_MAPPED=1` a texture
///   view starts at the first level an upload found mapped
///   (`Holds::visible_mip`). Texture views are not kept then.
/// - An entry made without a raw twin is not copied where a twin is asked
///   (made again, with one).
/// - Everything else [`make_twinned`] reads is fixed for the run (switches
///   read once: `VICTORY_VIEW_BYTES`, `VICTORY_SRGB_CAST`, the raw twins)
///   or the copy's own (its buffer, start and width; the texture's
///   description).
///
/// What a kept view holds alive (`Kept`) lives until the entry is let go:
/// no recording used it for [`shared::AGE`] frames, room for another, its
/// stamp no longer held, or the switch went off. The slots it is copied
/// into take their own reference, as before. Cost: a heap the card does not
/// see of 131,072 descriptors (4 MiB at 32 bytes) and up to some 15 MB of
/// tables; no slot of the heaps the card sees.
fn views_shared() -> bool {
    crate::asked!("VICTORY_VIEWS_SHARED")
}

/// What is kept with a view for every thread: the view (the guard above),
/// whether its raw twin was made, and what it holds alive.
type SharedValue = (View, bool, Kept);

type SharedShard = shared::Shard<[u32; 3], Stamp, SharedValue, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

/// The views kept for every thread ([`views_shared`]): shard `s`'s place
/// `at` is at slots `2 * (s * PER_SHARD + at)` (the view) and the next (its
/// raw twin) of a heap the card does not see.
struct SharedViews {
    shards: Vec<Mutex<SharedShard>>,
    _heap: ID3D12DescriptorHeap,
    step: usize,
    start: usize,
}

// SAFETY: descriptor heaps are free-threaded; each place of the heap is
// written and read only under its shard's lock.
unsafe impl Send for SharedViews {}
// SAFETY: as above.
unsafe impl Sync for SharedViews {}

impl SharedViews {
    /// The views kept, made the first time they are asked for; `None` if no
    /// heap could be made (views are then made as before).
    fn get() -> Option<&'static SharedViews> {
        static VIEWS: std::sync::OnceLock<Option<SharedViews>> = std::sync::OnceLock::new();
        VIEWS.get_or_init(SharedViews::new).as_ref()
    }

    fn new() -> Option<SharedViews> {
        let host = host()?;
        let places = shared::SHARDS as u32 * shared::PER_SHARD;
        // SAFETY: plain object creation and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2 * places,
                    ..Default::default()
                })
                .inspect_err(|e| tracing::warn!(error = %e, "no heap to keep views for every thread in: they are made as before"))
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(SharedViews {
                shards: (0..shared::SHARDS).map(|_| Mutex::new(shared::Shard::new(shared::PER_SHARD))).collect(),
                _heap: heap,
                step,
                start,
            })
        }
    }

    /// Slot `which` (0: the view, 1: its raw twin) of place `at` of shard
    /// `shard`.
    fn slot(&self, shard: usize, at: u32, which: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(shard < shared::SHARDS && at < shared::PER_SHARD && which < 2);
        let place = shard * shared::PER_SHARD as usize + at as usize;
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + (2 * place + which) * self.step }
    }

    /// `f` on shard `shard` under its lock; what the entries it let go held
    /// is dropped once the lock is let go.
    fn with<T>(&self, shard: usize, f: impl FnOnce(&mut SharedShard) -> T) -> T {
        let (out, gone) = {
            let mut kept = self.shards[shard].lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            let had = kept.len();
            let out = f(&mut kept);
            let gone = kept.take_gone();
            #[cfg(feature = "diagnostics")]
            if kept.len() != had {
                SHARED_HELD.fetch_add(kept.len() as i64 - had as i64, std::sync::atomic::Ordering::Relaxed);
            }
            (out, gone)
        };
        #[cfg(feature = "diagnostics")]
        {
            SHARED[SHARED_AGED].add(gone.1[0]);
            SHARED[SHARED_ROOM].add(gone.1[1]);
        }
        drop(gone);
        out
    }
}

/// Set when a view is kept for every thread; cleared when the switch is
/// found off and what is kept is let go ([`shared_let_go`]).
static SHARED_KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`views_shared`] switched off: every view kept for every thread is let
/// go, by the first thread that makes a view after (one load when nothing
/// is kept).
fn shared_let_go() {
    use std::sync::atomic::Ordering::Relaxed;
    if !SHARED_KEPT.load(Relaxed) || !SHARED_KEPT.swap(false, Relaxed) {
        return;
    }
    if let Some(views) = SharedViews::get() {
        for shard in 0..shared::SHARDS {
            views.with(shard, SharedShard::clear);
        }
    }
}

/// [`make_twinned`] of `view`, the view the record `words` names, at `at`
/// with its raw twin at `twin` (a thread's slots for a recording,
/// [`ListViews`]), copied from the view kept for every thread while its
/// stamp holds, else made and kept ([`views_shared`]). Whether it was
/// copied so.
fn make_shared(
    view: &View,
    words: [u32; 3],
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<(Kept, bool)> {
    use stamped::Held;
    let Some(views) = SharedViews::get() else {
        return make_twinned(view, at, twin).map(|kept| (kept, false));
    };
    let frame = crate::frame::current();
    let shard = shared::shard_of(&words);
    // The kept view's descriptors into this thread's slots, and what says
    // whether they stand, under the shard's lock; the stamp is looked at
    // once it is let go (the entry does not change while it is kept, and
    // the slots are this thread's: made over if it does not hold).
    let looked = views.with(shard, |kept| {
        let found = kept.look(&words, frame)?;
        let (shown, twinned, made) = found.value;
        if shown != view || (twin.is_some() && !*twinned) {
            return Some(Err(found.serial));
        }
        copy_one(at, views.slot(shard, found.at, 0));
        if let Some(twin) = twin {
            copy_one(twin, views.slot(shard, found.at, 1));
        }
        Some(Ok((found.serial, *found.stamp, made.clone())))
    });
    let mut cause = SHARED_MISSING;
    match looked {
        Some(Ok((serial, mut stamp, kept))) => {
            let mut held = Held::Same;
            if stamp_holds(view, &mut stamp, &mut held) {
                // (Its copies found the same again: the count they were
                // found at is the one now, for the next look.)
                if held == Held::Renewed {
                    views.with(shard, |kept| kept.renew(&words, serial, stamp));
                }
                #[cfg(feature = "diagnostics")]
                SHARED[if held == Held::Same { SHARED_SAME } else { SHARED_RENEWED }].add(1);
                return Some((kept, true));
            }
            views.with(shard, |kept| kept.let_go(&words, serial));
            cause = if held == Held::TextureMoved { SHARED_TEXTURE } else { SHARED_BUFFER };
        }
        Some(Err(serial)) => {
            views.with(shard, |kept| kept.let_go(&words, serial));
            cause = SHARED_OTHER;
        }
        None => {}
    }
    #[cfg(feature = "diagnostics")]
    SHARED[cause].add(1);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cause;
    // Made as `make_stamped` makes it: its stamp read before the make, a
    // buffer view's copies as the make found them.
    MADE_ON.set(None);
    NOT_EXACT.set(false);
    let before = stamp_before(view);
    let kept = make_twinned(view, at, twin);
    let stamp = match before {
        Some(Stamp::Buffer { moved, .. }) => MADE_ON.take().map(|(found, home)| Stamp::Buffer { moved, found, home }),
        other => other,
    };
    // (Not kept: a buffer view made on its buffer's copy where a later make
    // may find one of its own bytes, and with `VICTORY_SHOW_MAPPED` a
    // texture view, whose first level its stamp does not hold.)
    let stamp = stamp.filter(|stamp| !NOT_EXACT.get() && !(matches!(stamp, Stamp::Texture { .. }) && crate::resource::show_mapped()));
    if let Some(made) = &kept {
        if let Some(stamp) = stamp {
            let twinned = twinned(view) && twin.is_some();
            views.with(shard, |kept| {
                if let Some(place) = kept.store(words, stamp, (view.clone(), twinned, made.clone()), frame) {
                    copy_one(views.slot(shard, place, 0), at);
                    if twinned && let Some(twin) = twin {
                        copy_one(views.slot(shard, place, 1), twin);
                    }
                }
            });
            SHARED_KEPT.store(true, std::sync::atomic::Ordering::Relaxed);
        } else {
            #[cfg(feature = "diagnostics")]
            SHARED[SHARED_UNKEPT].add(1);
        }
    }
    kept.map(|kept| (kept, false))
}

/// [`SHARED`]'s counters: views copied with their stamp the same, copied
/// after their copies were found the same again; made because a buffer
/// view's copies changed, because a texture view's host copy or first
/// level changed, because the entry was of another view or had no raw
/// twin, because none was kept; made and not kept (no stamp); entries let
/// go because no recording used them for [`shared::AGE`] frames, and for
/// room.
#[cfg(feature = "diagnostics")]
const SHARED_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
const SHARED_RENEWED: usize = 1;
const SHARED_BUFFER: usize = 2;
const SHARED_TEXTURE: usize = 3;
const SHARED_OTHER: usize = 4;
const SHARED_MISSING: usize = 5;
#[cfg(feature = "diagnostics")]
const SHARED_UNKEPT: usize = 6;
#[cfg(feature = "diagnostics")]
const SHARED_AGED: usize = 7;
#[cfg(feature = "diagnostics")]
const SHARED_ROOM: usize = 8;

/// Since the last frame line ([`views_shared`]): the counts named by the
/// `SHARED_*` constants.
#[cfg(feature = "diagnostics")]
static SHARED: [crate::striped::Striped; 9] = [const { crate::striped::Striped::new() }; 9];

/// Views kept for every thread now.
#[cfg(feature = "diagnostics")]
static SHARED_HELD: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// For the frame-rate line (`split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn shared_line(frames: f64) {
    let [same, renewed, buffer, texture, other, missing, unkept, aged, room] =
        std::array::from_fn(|i| SHARED[i].take() as f64 / frames);
    if same + renewed + buffer + texture + other + missing + aged + room == 0.0 {
        return;
    }
    tracing::info!(
        "views kept for every thread per frame (VICTORY_VIEWS_SHARED {}): {same:.0} copied, {renewed:.0} copied after their \
         copies were found the same; made: {buffer:.0} for a buffer view's copies changed, {texture:.0} for a texture's host \
         copy or first level changed, {other:.0} for another view or no raw twin kept, {missing:.0} none kept; {unkept:.0} \
         made and not kept; let go: {aged:.0} unused for {} frames, {room:.0} for room; {} kept now",
        if views_shared() { "on" } else { "off" },
        shared::AGE,
        SHARED_HELD.load(std::sync::atomic::Ordering::Relaxed)
    );
}
