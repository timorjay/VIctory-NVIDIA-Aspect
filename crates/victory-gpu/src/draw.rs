//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use victory_shader::resource::RootIndexedView;
use victory_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

mod heap_sweep;
#[cfg(test)]
mod heap_sweep_tests;
mod roots;
mod stage_time;
// What the pass over textures picked by index did with each slot, for the
// frame line.
mod heap_outcomes;
// `VICTORY_HEAP_RECHECK_JOURNAL`: its looks again by the write journal.
mod recheck_journal;
// `VICTORY_HEAP_PASS_AHEAD`: the pass over textures picked by index ahead of
// the lists, on a thread of ours.
mod heap_ahead;
// `VICTORY_SAMPLE_MASK_RESET`: a pipeline set ends the sample mask; and the
// order the title sets the two in, for the frame line.
mod mask_reset;

pub(crate) use heap_ahead::wake as heap_pass_ahead;
pub(crate) use heap_sweep::HeapSweep;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address.
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// Host states of a depth target, and of a texture shaders read.
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

thread_local! {
    /// While a draw is prepared (`State::bind`, then its targets' states):
    /// the depth target the draw only tests (0: none, or one it writes),
    /// and whether a view its shaders read is of that same texture.
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    /// While a stage's tables are walked (`State::tables`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// Diagnostics, beside [`STORES`]: the title pipeline whose stage's
    /// tables are walked, so that wide declared writes through views in
    /// tables name their shaders (`crate::host::wide_write`; 0: none).
    #[cfg(feature = "diagnostics")]
    static DECLARING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// While `State::early_textures` runs the texture pass: the
    /// milliseconds and the bytes that run may take, in place of the
    /// pass's own per frame, and whether it runs before a bake's draw.
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
}

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`VICTORY_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`VICTORY_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("VICTORY_EARLY_TEXTURES_MS", 12), ms("VICTORY_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`VICTORY_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`VICTORY_RECHECK_SOON=0`: after four, as
/// before).
fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
const BAKE_AHEAD: [u64; 2] = [12, 2];

/// Whether the pass over textures picked by index tells the queue what came
/// of its slots a batch at a time ([`Tells`]; `VICTORY_QUEUE_BATCH=1`; off by
/// default; also by `VICTORY_AB`: what is held is told when the pass ends
/// either way).
///
/// trustno1-coder/VIctory-NVIDIA abf1020d (`VICTORY_QUEUE_BATCH`, on by
/// default there; GPL-3.0): a take of the queue's lock for a batch, where
/// each slot took it once or twice (90,000-250,000 slots in 5 s of a
/// cutscene, while the title's recording threads took it for every record
/// they made); the pass had spent 143-400 ms per 5 s of cutscene waiting
/// for that lock (their lock-by-place counters, 4cee21f3). With the queue's
/// marks (`VICTORY_QUEUE_MARKS`) and `VICTORY_STAGED_ASK_ALL=0` there, the
/// gameplay frame 39.5 -> 33.9 ms, p95 54 -> 34.7 ms ("Chain z1"; no
/// figure for this alone).
fn queue_batch() -> bool {
    crate::asked!("VICTORY_QUEUE_BATCH")
}

/// Whether the pass takes what the queue knows of a slot looked at again
/// (`TextureQueue::checked`, a recheck's memory and fingerprint) with the
/// slots due, in the same take of the lock, instead of asking it slot by
/// slot under the lock each time (on by default, `VICTORY_QUEUE_DUE_KNOWN=0`
/// off; also by `VICTORY_AB`, read once a pass). What was taken is used
/// only while the queue's marks say it holds the write handed out still;
/// else asked then, as before. From the same commit (abf1020d, part of its
/// `VICTORY_QUEUE_BATCH`).
fn queue_due_known() -> bool {
    crate::toggled!("VICTORY_QUEUE_DUE_KNOWN")
}

/// What the pass over textures picked by index found of its slots, told to
/// the queue [`Tells::BATCH`] slots at a time and when the pass ends
/// (`HostHeap::texture_slots_told`), with [`queue_batch`]; else each at once,
/// as before. A slot's entry is told of after a few more slots' work, as it
/// would be had the pass's thread been held up for that long: the queue drops
/// what is told of a write that is not the one it holds now
/// (`TextureQueue::same`), as it does when another thread wrote the slot
/// between the pass's look and its tell.
struct Tells<'a> {
    host: &'a crate::descriptor::host::HostHeap,
    told: Vec<(u32, u64, crate::descriptor::host::Told)>,
}

impl Tells<'_> {
    /// Few slots' work (some microseconds each), so that a pass that takes
    /// the slots due meanwhile on another thread finds few of these told
    /// late.
    const BATCH: usize = 16;

    fn tell(&mut self, index: u32, write: u64, what: crate::descriptor::host::Told) {
        use crate::descriptor::host::Told;
        if !queue_batch() {
            let host = self.host;
            match what {
                Told::Done(again) => host.texture_slot_done(index, write, again),
                Told::Recheck(due, checked) => host.texture_slot_recheck(index, write, due, checked),
                Told::Later(frame, most) => host.texture_slot_later(index, write, frame, most),
                Told::Held(due) => host.texture_slot_held(index, write, due),
            }
            return;
        }
        self.told.push((index, write, what));
        if self.told.len() >= Self::BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.host.texture_slots_told(&mut self.told);
    }
}

impl Drop for Tells<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table. The last three are further
/// permutations (trustno1-coder/VIctory-NVIDIA, as of 1586707f; GPL-3.0).
const BAKE_PIXEL_SHADERS: [&str; 7] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "fa455c8a3c32577b",
    "d126bcae5d5d8d26",
    "fcee612943c008e0",
];

/// The geometry stages every permutation of the decoration bake shares (the
/// vertex shader of its full-screen triangle and the mesh shader that
/// projects the decorations), so that a pixel shader not listed above is
/// caught too. From the same fork and commit.
const BAKE_GEOMETRY_SHADERS: [&str; 2] = ["089d6271be6650ef", "d4111a6e6ea49d91"];

/// Whether `shader` is a program of the title's decoration bake.
fn bake_shader(shader: &crate::pipeline::Shader) -> bool {
    let h = shader.hash.as_str();
    BAKE_PIXEL_SHADERS.contains(&h) || BAKE_GEOMETRY_SHADERS.contains(&h)
}

/// Whether a draw with the title pipeline `pipeline` bound gets the pass of
/// its own ahead of a bake ([`State::early_textures`]): written-down lists
/// (`crate::list::thin`) translate such draws at the title's call. Known at
/// the bind, by the pipeline's programs, before its host pipeline is made.
pub(crate) fn bake_pipeline(pipeline: This) -> bool {
    early_budgets().1 > 0 && crate::pipeline::shaders_any(pipeline, bake_shader)
}

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `VICTORY_WRITE_SKIP=0` declares
/// every such range, as before.
fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`VICTORY_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^30. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `VICTORY_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer.
///
/// `VICTORY_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// The records clamped by the pass opened last ([`batches`]).
struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`VICTORY_INDIRECT_BATCH=2`).
    wrote: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// Part 3's P9: the pixels of each 2x2 quad the title's sample mask keeps
    /// (`OMSetSampleMaskX`, [`State::set_sample_mask`]) when it leaves some out:
    /// draws then take their pipeline's masked twin
    /// (`crate::pipeline::host_pipeline_masked`). `None`: every pixel (a list's
    /// reset, or `VICTORY_SAMPLE_MASK=0`).
    pixel_mask: Option<u32>,
    /// Since `pixel_mask` was set: whether a draw took the masked twin, and
    /// whether a pipeline was set after it ([`mask_reset`]).
    mask_drawn: std::cell::Cell<bool>,
    mask_carried: bool,
    /// Whether the last draw's pipeline was the masked twin
    /// ([`State::graphics_pipeline`]), so that its launch stage is the one asked
    /// for after it ([`State::launch_stage`]).
    masked_bound: bool,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The host state the bound depth view needs ([`depth_state`]).
    depth_state: u32,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// LOCAL (fxceless a35c557393): the formats of the views
    /// [`State::set_targets`] bound (eight targets, then depth), for the
    /// draws' pipelines (`crate::pipeline::host_pipeline_for`).
    target_formats: crate::pipeline::host::TargetFormats,
    /// The render target views and the depth view the host list has, once
    /// it has any ([`State::set_targets`]): per view the host texture (0:
    /// a null view) and what its descriptor says.
    host_targets: Option<(Vec<TargetKey>, Option<TargetKey>)>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The indirect records clamped last, if later draws may still read
    /// them ([`windows`]).
    window: Option<Window>,
    /// The records clamped in a batch, if later executions may still read
    /// them ([`batches`]).
    batch: Option<Batch>,
    /// Mesh records launched by the card (`crate::launch`): nothing that
    /// may write arguments was recorded since our last wait for every
    /// shader write (where a batch would have been opened anew).
    launch_ordered: bool,
    /// A dispatch since the title's last wait, which under
    /// `VICTORY_INDIRECT_BATCH=2`'s reading counts from that wait on.
    launch_wrote: bool,
    /// The user data bound last, of the last stage that has some (for the
    /// report of a removed device, `crate::host::indirects`).
    #[cfg(feature = "diagnostics")]
    user: Vec<u32>,
    /// The tables the last bind made afresh for a program the stand-in for
    /// the indirect light follows (`crate::ambient`): root parameter, bytes
    /// into the view heap.
    ambient_tables: Vec<(u8, u32)>,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    host_heaps: [usize; 2],
    /// Tables made afresh in this list: (table, slot count, contents) → first
    /// dynamic slot.
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Direct table entries brought up to date in this list, and as of what
    /// (`VICTORY_DIRECT_MEMO`, [`State::table_entry_memo`]).
    direct_ready: std::collections::HashMap<(u64, ResourceType), DirectReady, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The far tables kept that the list bound (`VICTORY_FAR_TABLES`;
    /// `crate::descriptor::host::far`): title heap, copy; given back with
    /// its dynamic slots.
    far_held: Vec<(usize, u32)>,
    /// The block of them the list's tables are handed out of now
    /// (`VICTORY_LIST_BLOCKS`, [`take_slots`]): its place in `dynamic`, and
    /// its next free slot.
    block: Option<(usize, u32)>,
    /// Root SRVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    /// What the host list holds of each root parameter, graphics and
    /// compute ([`bind_dirty`]).
    set_roots: [roots::Roots; 2],
    /// Room `bind` fills for every draw that reads title memory by
    /// address, and `tables` for every table made afresh with views picked
    /// by index ([`bind_scratch`]): root view addresses, written addresses,
    /// root constants; selected slots.
    scratch: Scratch,
}

/// Vectors a bind fills and empties again ([`bind_scratch`]).
#[derive(Default)]
struct Scratch {
    addresses: Vec<u64>,
    written: Vec<u64>,
    constants: Vec<u32>,
    selected: Vec<u32>,
}

/// Whether a draw sets only the root arguments its host list does not hold
/// already (`VICTORY_BIND_DIRTY=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs). Every draw set all of
/// them: user data, root views, one-view tables (`bind`, `root_uav`,
/// `root_srv_table`). What it leaves out, and why the list is the same
/// without it, is in [`roots`]. Everything else a draw does for them (the
/// host copies refreshed, written ranges noted, slots made) is done as
/// before; only the driver calls that would set the same value again are
/// left out. Counted on the frame line ([`bind_line`]).
fn bind_dirty() -> bool {
    crate::asked!("VICTORY_BIND_DIRTY")
}

/// Whether the vectors a bind fills for a draw that reads title memory by
/// address (`memory_ready`: root view addresses, written addresses, root
/// constants) and for a table made afresh with views picked by index
/// (`tables`: the slots selected) are the list state's, emptied and filled
/// again, instead of new ones each draw (`VICTORY_BIND_SCRATCH=1`; off by
/// default; with `VICTORY_AB` naming it, on and off while the title runs).
/// They hold the same values in the same order either way. Counted on the
/// frame line ([`bind_line`]).
fn bind_scratch() -> bool {
    crate::asked!("VICTORY_BIND_SCRATCH")
}

/// Root arguments set by `bind` since the last frame line, and those left
/// out as the list held them ([`bind_dirty`]); vectors filled in the list
/// state's room ([`bind_scratch`]).
static BOUND: [crate::striped::Striped; 3] = [const { crate::striped::Striped::new() }; 3];

/// For the frame-rate line (`split_line`), with either switch on.
#[cfg(feature = "diagnostics")]
pub(crate) fn bind_line(frames: f64) {
    crate::indirect::lean::line(frames);
    stage_time::line(frames);
    heap_outcomes::line(frames);
    heap_ahead::line(frames);
    recheck_journal::line(frames);
    mask_reset::line(frames);
    let [set, skipped, scratch] = std::array::from_fn(|i| BOUND[i].take() as f64 / frames);
    let [kept, made] = std::array::from_fn(|i| DIRECT[i].take() as f64 / frames);
    let [cbv, halves, past, all, in_place] = std::array::from_fn(|i| FRESH_WHY[i].take() as f64 / frames);
    let [a256, a16, odd] = std::array::from_fn(|i| CBV_ALIGN[i].take() as f64 / frames);
    if a256 + a16 + odd > 0.0 {
        tracing::info!("constant buffer views in fresh tables per frame: {a256:.0} at 256-byte aligned addresses, {a16:.0} at 16 only, {odd:.0} other");
    }
    if all > 0.0 {
        tracing::info!(
            "tables per frame: {all:.0} bound; made afresh for a constant buffer view {cbv:.0}, a 16-bit view shown \
             converted {halves:.0}, reaching past the host heap's end {past:.0}; kept in place with a constant buffer view \
             {in_place:.0} (VICTORY_CBV_IN_PLACE)"
        );
        let at: Vec<String> = PAST_AT
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let n = n.take() as f64 / frames;
                (n >= 0.5).then(|| format!("{}k {n:.0}", (i << 17) / 1000))
            })
            .collect();
        if !at.is_empty() {
            tracing::info!("tables past the host heap's end per frame, by the title slot they reach from (131,072 a step): {}", at.join(", "));
        }
    }
    let no_slots = NO_SLOTS.take();
    if no_slots > 0 {
        tracing::info!(
            "draws dropped since the last line because a table found no free dynamic slots: {no_slots} ({:.2} a frame)",
            no_slots as f64 / frames
        );
    }
    #[cfg(windows)]
    {
        let [cached, locked, created] = crate::resource::PLACED_LOOKS.each_ref().map(|n| n.take() as f64 / frames);
        if cached + locked > 0.0 {
            tracing::info!(
                "placed textures looked up per frame: {cached:.0} answered by the thread's own cache (VICTORY_PLACED_CACHE), \
                 {locked:.0} through the global map's lock, {created:.0} of those made"
            );
        }
    }
    if kept + made > 0.0 {
        tracing::info!(
            "direct table entries per frame: {kept:.0} left as the list had them, {made:.0} brought up to date \
             (VICTORY_DIRECT_MEMO)"
        );
    }
    if !bind_dirty() && !bind_scratch() && set + skipped + scratch == 0.0 {
        return;
    }
    tracing::info!(
        "root arguments per frame: {set:.0} set, {skipped:.0} left as the list held them (VICTORY_BIND_DIRTY); \
         {scratch:.0} vectors filled in the list's room (VICTORY_BIND_SCRATCH)"
    );
}

impl Drop for State {
    fn drop(&mut self) {
        crate::descriptor::release_far(&self.far_held);
        // (`VICTORY_DYN_BLOCKS`: under one take of each heap's lock.)
        if crate::descriptor::host::dyn_blocks() {
            return crate::descriptor::release_dynamic_all(&self.dynamic);
        }
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its tables were made in are given back, not kept
    /// until the title resets the list. A frame of the opening cutscene
    /// asks for 12,500 tables; held until the resets they ran the 131,072
    /// slots out, and up to 4,900 draws a frame went without their tables.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        if self.tables_gone && self.dynamic.is_empty() && self.far_held.is_empty() {
            return;
        }
        // (The far tables it bound may be made again or let go from now on.)
        crate::descriptor::release_far(&self.far_held);
        self.far_held.clear();
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a list ran again after its descriptor tables were given back"));
        }
        // (`VICTORY_SLOTS_BESIDE`: handed to a thread of their own; given
        // back below, as before, where it cannot take them.)
        if crate::descriptor::slots_beside() && !self.dynamic.is_empty() {
            let ranges = std::mem::take(&mut self.dynamic);
            if let Err(back) = crate::descriptor::release_dynamic_soon(ranges) {
                self.dynamic = back;
            }
        }
        // (`VICTORY_DYN_BLOCKS`: under one take of each heap's lock.)
        if crate::descriptor::host::dyn_blocks() {
            crate::descriptor::release_dynamic_all(&self.dynamic);
            self.dynamic.clear();
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        // (Its block, if it had one, went back with them.)
        self.block = None;
        self.fresh_tables.clear();
        self.direct_ready.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.tables_gone = true;
    }

    /// The dynamic slots the list's tables hold now, all heaps together
    /// (with diagnostics, `crate::host`'s held slots line).
    pub(crate) fn dynamic_slots(&self) -> u64 {
        self.dynamic.iter().map(|&(_, _, n)| u64::from(n)).sum()
    }

    /// The list is closed: no table is taken from its block any more, and
    /// the block's unused end goes back (`VICTORY_LIST_BLOCKS`).
    pub(crate) fn closed(&mut self) {
        give_tail(&mut self.dynamic, &mut self.block);
    }
}

/// `n` consecutive dynamic slots of `host` (the host heap of the title heap
/// at `heap`) for a table of a list, noted in its `dynamic` to go back with
/// its others; the first's index. With
/// [`crate::descriptor::host::list_blocks`]: the next ones of the list's
/// `block` if it has them, else the first of a new block
/// ([`crate::descriptor::host::HostHeap::dynamic_block`]; the old block's
/// unused end goes back first). Else, and for a table no block holds, as
/// before ([`crate::descriptor::host::HostHeap::dynamic`]). (On the state's
/// two fields, borrowed apart from the rest of it.)
fn take_slots(
    dynamic: &mut Vec<(usize, u32, u32)>,
    block: &mut Option<(usize, u32)>,
    heap: usize,
    host: &crate::descriptor::host::HostHeap,
    n: u32,
) -> Option<u32> {
    use crate::descriptor::host::{LIST_BLOCK, LIST_BLOCKS, list_blocks};
    if !list_blocks() {
        let first = host.dynamic(n)?;
        dynamic.push((heap, first, n));
        return Some(first);
    }
    if let Some(first) = from_block(dynamic, block, heap, n) {
        LIST_BLOCKS[1].add(1);
        return Some(first);
    }
    // (Too few left in it, or of another heap: its unused end goes back.)
    give_tail(dynamic, block);
    let (first, len) = host.dynamic_block(n, LIST_BLOCK)?;
    if len > n {
        *block = Some((dynamic.len(), first + n));
        LIST_BLOCKS_EVER.store(true, Ordering::Relaxed);
        LIST_BLOCKS[1].add(1);
    }
    dynamic.push((heap, first, len));
    Some(first)
}

/// Whether a list ever took a block ([`take_slots`]): else no list has one
/// to give back at its close.
pub(crate) static LIST_BLOCKS_EVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `n` slots out of the list's `block` (its place in `dynamic`, and its next
/// free slot), if the block is of title heap `heap` and has them: the
/// first's index.
fn from_block(dynamic: &[(usize, u32, u32)], block: &mut Option<(usize, u32)>, heap: usize, n: u32) -> Option<u32> {
    let (i, next) = (*block)?;
    let (h, first, len) = *dynamic.get(i)?;
    (h == heap && next + n <= first + len).then(|| {
        *block = Some((i, next + n));
        next
    })
}

/// The list's `block` is given up: its unused end (title heap, first slot,
/// count), if any, which its entry in `dynamic` no longer holds.
fn block_tail(dynamic: &mut [(usize, u32, u32)], block: &mut Option<(usize, u32)>) -> Option<(usize, u32, u32)> {
    let (i, next) = block.take()?;
    let (heap, first, len) = dynamic.get_mut(i)?;
    let end = *first + *len;
    (next < end).then(|| {
        *len = next - *first;
        (*heap, next, end - next)
    })
}

/// [`block_tail`], given back.
fn give_tail(dynamic: &mut [(usize, u32, u32)], block: &mut Option<(usize, u32)>) {
    if let Some((heap, first, n)) = block_tail(dynamic, block) {
        crate::descriptor::release_dynamic(heap, first, n);
        crate::descriptor::host::LIST_BLOCKS[3].add(u64::from(n));
    }
}

#[cfg(test)]
mod list_block_tests {
    use super::{block_tail, from_block};

    /// `VICTORY_LIST_BLOCKS`: tables are handed out of the list's block in
    /// order while it has room and is of their heap; its unused end goes
    /// back and its entry keeps what was handed out.
    #[test]
    fn tables_come_out_of_the_block_and_its_end_goes_back() {
        let heap = 0x5000;
        // A table before, then the block: 1,024 slots from 2,000.
        let mut dynamic = vec![(heap, 100, 8), (heap, 2000, 1024)];
        let mut block = Some((1, 2000 + 10));
        assert_eq!(from_block(&dynamic, &mut block, heap, 20), Some(2010));
        assert_eq!(from_block(&dynamic, &mut block, heap, 1), Some(2030));
        assert_eq!(block, Some((1, 2031)));
        // Another heap's table: not out of this block.
        assert_eq!(from_block(&dynamic, &mut block, 0x6000, 1), None);
        // Too long for what is left.
        assert_eq!(from_block(&dynamic, &mut block, heap, 1024 - 31 + 1), None);
        assert_eq!(from_block(&dynamic, &mut block, heap, 1024 - 31), Some(2031));
        assert_eq!(from_block(&dynamic, &mut block, heap, 1), None, "full");
        // A full block gives nothing back.
        assert_eq!(block_tail(&mut dynamic, &mut block), None);
        assert_eq!(block, None);
        assert_eq!(dynamic[1], (heap, 2000, 1024));
        // One used in part: the rest goes back, its entry keeps the start.
        let mut block = Some((1, 2000 + 300));
        assert_eq!(block_tail(&mut dynamic, &mut block), Some((heap, 2300, 724)));
        assert_eq!(dynamic[1], (heap, 2000, 300));
        assert_eq!(from_block(&dynamic, &mut block, heap, 1), None, "given up");
        assert_eq!(block_tail(&mut dynamic, &mut None), None);
    }
}

/// An experiment on the title's scissor rectangles (`VICTORY_SCISSOR_TEST=full`):
/// they are all widened to the whole target. The title's room at
/// the start of the prologue lost its walls in five runs of seven, and in
/// those runs the player's body and the world outside were cut by one
/// rectangle around the window (run 85, frame 2046): one run with this on
/// says whether the walls are drawn and cut away by such a rectangle, or
/// not drawn at all. Off by default: a rectangle the title sets is part of
/// its picture.
fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SCISSOR_TEST").as_deref() == Ok("full"))
}

/// An experiment on mesh draws (`VICTORY_MESH_TEST`): 1 for `skip` (none
/// is issued), 2 for `scissor` (each runs its shaders but rasterises one
/// pixel), 0 otherwise. It tells a card hung by a mesh shader from one hung
/// by what the shader's triangles cover.
fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

/// `VICTORY_MESH_TEST=keep:<hex digits>[:<hex digits>]`: only the mesh
/// draws whose mesh shader's hash ends in one of the first digits (and
/// whose digit before it is one of the second, if given) are issued: a
/// search for the shaders that stop the card.
fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("VICTORY_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: crate::striped::Striped = crate::striped::Striped::new();

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load()
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The draws dropped since [`take_dropped`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `VICTORY_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`VICTORY_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot.
///
/// Kept by part (the slot's number modulo [`HEAP_ROUND`]), each part a list
/// of the slots that have a range: a part is forgotten, and the ranges
/// walked, by what is there, not over every slot up to the highest (a walk
/// of hundreds of thousands of empty slots at every pass before; after
/// tiadiff/VIctory-NVIDIA-LowStutter a18910fb, written here for this tree).
/// The legacy form of [`HeapSweep`] (`VICTORY_INDEX_HEAP_SPANS=0`): the
/// spans of a pass are made from all of its ranges.
#[derive(Default)]
pub(crate) struct HeapRanges<T> {
    /// Per part: (slot, range).
    parts: Vec<Vec<(u32, (T, u64, u64))>>,
    /// Per slot: its place in its part's list, plus one (0: none).
    at: Vec<u32>,
}

impl<T> HeapRanges<T> {
    pub(crate) const fn new() -> Self {
        HeapRanges { parts: Vec::new(), at: Vec::new() }
    }

    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let index = slot as usize;
        if self.parts.is_empty() {
            self.parts.resize_with(HEAP_ROUND as usize, Vec::new);
        }
        let part = &mut self.parts[(u64::from(slot) % HEAP_ROUND) as usize];
        let at = self.at.get(index).copied().unwrap_or(0);
        match (at, range) {
            (0, None) => {}
            (0, Some(range)) => {
                if index >= self.at.len() {
                    self.at.resize(index + 1, 0);
                }
                part.push((slot, range));
                self.at[index] = part.len() as u32;
            }
            (at, Some(range)) => part[at as usize - 1].1 = range,
            (at, None) => {
                part.swap_remove(at as usize - 1);
                if let Some(&(moved, _)) = part.get(at as usize - 1) {
                    self.at[moved as usize] = at;
                }
                self.at[index] = 0;
            }
        }
    }

    /// The range kept for `slot`.
    #[cfg(test)]
    fn get(&self, slot: u32) -> Option<&(T, u64, u64)> {
        let at = self.at.get(slot as usize).copied().unwrap_or(0);
        (at != 0).then(|| &self.parts[(u64::from(slot) % HEAP_ROUND) as usize][at as usize - 1].1)
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    fn forget_part(&mut self, part: u32, parts: u32) {
        if u64::from(parts) == HEAP_ROUND {
            if let Some(list) = self.parts.get_mut(part as usize) {
                for &(slot, _) in list.iter() {
                    self.at[slot as usize] = 0;
                }
                list.clear();
            }
            return;
        }
        let slots: Vec<u32> = self.parts.iter().flatten().map(|e| e.0).filter(|slot| slot % parts == part).collect();
        for slot in slots {
            self.set(slot, None);
        }
    }

    /// Forgets every slot.
    fn clear(&mut self) {
        self.parts.iter_mut().for_each(Vec::clear);
        self.at.iter_mut().for_each(|a| *a = 0);
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.parts.iter().flatten().map(|e| &e.1)
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// A slot taken out of the middle of its part's list leaves the others
    /// where they were found, and a slot set again replaces its range.
    #[test]
    fn slots_come_and_go_in_any_order() {
        let mut ranges = HeapRanges::new();
        let parts = HEAP_ROUND as u32;
        let slots: Vec<u32> = (0..6).map(|k| 5 + k * parts).collect();
        for (k, &slot) in slots.iter().enumerate() {
            ranges.set(slot, Some((k, slot as u64, 1)));
        }
        ranges.set(slots[1], None);
        ranges.set(slots[3], Some((99, 0, 0)));
        ranges.set(slots[0], None);
        ranges.set(10_000, None);
        assert!(ranges.get(slots[0]).is_none() && ranges.get(slots[1]).is_none());
        assert_eq!(ranges.get(slots[3]).map(|r| r.0), Some(99));
        for k in [2, 4, 5] {
            assert_eq!(ranges.get(slots[k]).map(|r| r.0), Some(k), "slot {}", slots[k]);
        }
        assert_eq!(ranges.ranges().count(), 4);
        ranges.forget_part(5, parts);
        assert_eq!(ranges.ranges().count(), 0);
        ranges.set(slots[2], Some((7, 0, 0)));
        assert_eq!(ranges.get(slots[2]).map(|r| r.0), Some(7));
        ranges.clear();
        assert!(ranges.get(slots[2]).is_none());
    }

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges::new();
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.get(slot).is_none(), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges::new());
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

/// Textures a pass makes from their small levels for want of room at most
/// (`crate::resource::make_small`; 256 KiB each at most by default).
const SMALL_PER_PASS: u32 = 512;

/// Bytes (whole console layouts) of textures made small that a pass with room
/// lets grow to their levels at most (`crate::resource::grow_small`).
const GROW_PER_PASS: u64 = 64 << 20;
/// Free bytes of the texture pool kept when copies made small grow there with
/// the card short of room (`grow_small`).
const GROW_KEEP_FREE: u64 = 512 << 20;

/// With the card past its line: whether the texture of slot `index`, which
/// has no host copy made from its view, is made from its small levels
/// (`crate::resource::make_small`, `VICTORY_SMALL_WHEN_FULL`), at most
/// [`SMALL_PER_PASS`] a pass (`made`) and while the card is under 97 % of
/// its budget with the texture blocks' free part (`resource::small_room`).
/// A shader view of a texture object, or a view of a texture placed in the
/// title's memory (what the title streams in, a face's skin among them: the
/// source's run lt5 found all 1,010 textures that waited for room so). From
/// cxchhh.
fn make_small_for(heap: &crate::descriptor::Heap, index: u32, made: &mut u32, memory: Option<[u64; 4]>) -> bool {
    use crate::resource::SMALL_WHY;
    if !crate::resource::small_when_full() {
        return false;
    }
    if *made >= SMALL_PER_PASS {
        SMALL_WHY[7].fetch_add(1, Ordering::Relaxed);
        return false;
    }
    if !crate::resource::small_room(memory) {
        SMALL_WHY[8].fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let small = match heap.handle(index).and_then(crate::descriptor::view) {
        Some(View::Shader(object, _)) => crate::resource::make_small(object as This),
        Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::resource::texture_at(address, &resource).is_some_and(crate::resource::make_small)
        }
        _ => {
            SMALL_WHY[9].fetch_add(1, Ordering::Relaxed);
            false
        }
    };
    *made += u32::from(small);
    small
}

/// Frames after its last change for which a slot whose texture was found
/// changed is looked at every frame ([`hot`]).
const HOT_FRAMES: u64 = 300;

/// Slots (by host heap and index) whose texture was found changed after
/// its upload, with the frame of the last change: textures the title writes
/// again and again from the CPU with nothing to tell of it. In
/// cxchhh's run lk2 two textures of 55,552 bytes (slots 136 and
/// 137) changed every 1 to 13 frames; the looks of [`RECHECK_FRAMES`] found
/// most changes 13 frames late and the host showed the old texels meanwhile:
/// flashes of wrong colour on far foliage and road signs. Such a texture is
/// looked at every frame while it keeps changing, as an engine treats a
/// texture the CPU writes as dynamic. `VICTORY_RECHECK_HOT` (on by
/// default, `=0` off: a look a frame for each such slot; `VICTORY_AB` can
/// flip it). Ported from cxchhh (its draw.rs part).
/// Measured here (two 900 s in-run A/Bs): -0.45 +- 1.19 and +1.27 +- 1.00
/// ms of frame, a cost within the noise.
static HOT: std::sync::Mutex<Option<std::collections::HashMap<(usize, u32), u64>>> = std::sync::Mutex::new(None);

/// Whether [`HOT`] is kept (`VICTORY_RECHECK_HOT`, on unless `0`).
fn hot_on() -> bool {
    crate::toggled!("VICTORY_RECHECK_HOT")
}

/// Slot `index` of heap `heap`'s texture was found changed in `frame`.
fn hot_note(heap: usize, index: u32, frame: u64) {
    if hot_on() {
        HOT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert((heap, index), frame);
    }
}

/// Whether slot `index` of heap `heap`'s texture changed within
/// [`HOT_FRAMES`] of `frame` (one that did not any more is forgotten).
fn hot(heap: usize, index: u32, frame: u64) -> bool {
    if !hot_on() {
        return false;
    }
    let mut map = HOT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = map.as_mut() else { return false };
    hot_rule(map, (heap, index), frame)
}

/// [`hot`]'s rule on `map`: changed within [`HOT_FRAMES`] of `frame`; a
/// slot past that is taken out.
fn hot_rule(map: &mut std::collections::HashMap<(usize, u32), u64>, key: (usize, u32), frame: u64) -> bool {
    match map.get(&key) {
        Some(&last) if frame.saturating_sub(last) <= HOT_FRAMES => true,
        Some(_) => {
            map.remove(&key);
            false
        }
        None => false,
    }
}

/// When a slot found unchanged by its look `looks` is looked at next, and
/// the looks counted then: in the next frame while it is hot ([`hot`]),
/// its looks not counted on; else at [`RECHECK_FRAMES`]'s next step
/// (`None`: no more looks).
fn next_look(hot: bool, looks: u8) -> (Option<u64>, u8) {
    if hot {
        return (Some(1), looks);
    }
    (RECHECK_FRAMES.get(usize::from(looks) + 1).copied(), looks.saturating_add(1))
}

/// How many frames apart a texture picked by index whose memory a look once
/// found changed with nothing to tell of it is looked at after
/// [`RECHECK_FRAMES`]' looks end, for good (`VICTORY_PAINTED_EVERY=<frames>`,
/// 16; at most 120; 0: no more looks, as before). Such memory is a texture
/// the title paints through another view of its pages: a played session here
/// (30 Nov, 65 min from a new game) warned of 201 of them, and once the five
/// looks found it as it was, a later paint showed only when its slot was
/// written again. A look reads its fingerprint (about 48 KiB). After
/// trustno1-coder/VIctory-NVIDIA cbf5d68d and 76db3ec3 (Chris James; off by
/// default there); part 3's P12. The memory is kept by its start address
/// ([`PAINTED_AT`], at most 4,096 of them), so it keeps its looks under any
/// slot.
fn painted_every() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| std::env::var("VICTORY_PAINTED_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16).min(120))
}

/// The start addresses of textures a look found painted ([`painted_every`]).
static PAINTED_AT: std::sync::Mutex<Option<std::collections::HashSet<u64>>> = std::sync::Mutex::new(None);

/// `at` holds a texture a look found changed with nothing to tell of it.
fn painted_note(at: u64) {
    if painted_every() == 0 {
        return;
    }
    let mut set = PAINTED_AT.lock().unwrap_or_else(|e| e.into_inner());
    let set = set.get_or_insert_with(Default::default);
    if set.len() >= 4096 {
        set.clear();
    }
    set.insert(at);
}

/// [`next_look`], then for memory found painted ([`painted_note`]) a look every
/// [`painted_every`] frames once the schedule has ended.
fn next_look_at(hot: bool, looks: u8, at: u64) -> (Option<u64>, u8) {
    match next_look(hot, looks) {
        (None, looks) if painted_every() > 0
            && PAINTED_AT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(&at)) =>
        {
            (Some(painted_every()), looks)
        }
        other => other,
    }
}

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`VICTORY_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether the full-card pass refuses a placed texture's slot before it
/// asks the system what of the texture's memory is mapped
/// (`VICTORY_FULL_REFUSE_EARLY=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs). See [`refused_before_looking`].
///
/// Before: with the card past its line, every due slot of a placed texture
/// had its memory asked for (`texture::mapped_bytes`, a `VirtualQuery` of the
/// kernel's) and took the lock of the slots found away
/// (`HostHeap::texture_slot_here`) before the pass found it could only hold
/// it back. In a 4-hour run on a 6 GB RTX 3060 Laptop upstream the card had
/// no room in 99.9 % of five-second windows, 97.4 % of the slots taken were
/// held back again, and the queries took 31 to 70 ms of each five seconds.
///
/// Source: the draw.rs half of trustno1-coder/VIctory-NVIDIA PR #3832 by
/// KuNQil-o (not merged there; its texture queue half is not ported). This
/// tree has no first-upload admission, so what can still be done with such a
/// slot on a full card is a small copy (`make_small_for`) or letting an
/// older host copy go.
fn full_refuse_early() -> bool {
    crate::asked!("VICTORY_FULL_REFUSE_EARLY")
}

/// With the card past its line ([`full_refuse_early`]): whether the slot of a
/// placed texture (`resource`, as its view holds it) can only be refused, so
/// its memory need not be asked for. Not where the slot has a host copy made
/// from any view (`made`, [`crate::descriptor::host::HostHeap::made`]): one
/// made from this view is brought up to date with no new memory
/// (`reupload_when_full`), and one that shows an older view still needs the
/// look at its memory, so that its copy is let go when the texture is
/// streamed out (`texture_slot_gone`), which is what makes room. Nor where a small copy may be made
/// ([`make_small_for`]); where it may not, counted as that counts.
fn refused_before_looking(made: bool, resource: &[u32; 14], small_made: u32, memory: Option<[u64; 4]>) -> bool {
    use crate::resource::SMALL_WHY;
    if made {
        return false;
    }
    if !crate::resource::small_when_full() {
        return true;
    }
    let why = if small_made >= SMALL_PER_PASS {
        7
    } else if !crate::resource::small_room(memory) {
        8
    } else if resource[0] == 1 {
        9
    } else {
        return false;
    };
    SMALL_WHY[why].fetch_add(1, Ordering::Relaxed);
    true
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`VICTORY_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`VICTORY_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, and the frames the oldest due one has waited.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: crate::striped::Striped = crate::striped::Striped::new();

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load()
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
type TargetKey = (usize, (usize, [u32; 7]));

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `VICTORY_ROOT_VIEW_MB` sets a limit again.)
fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    // (A shader resource view: a mesh's vertex stream, as a rule, which
    // `VICTORY_STREAM_BOUND` ends at the next texture.)
    let shadow = if srv {
        crate::shadow::streams::find_stream(address)?
    } else {
        crate::shadow::find(address, 1)?
    };
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if srv || gpu % 256 == 0 {
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some(gpu);
    }
    // (Behind a copy at its place that wrote them: as the card has them here.)
    if let Some((_, gpu)) = list.place_constant(address as usize, len as usize) {
        return Some(gpu);
    }
    list.fill_scratch(address as *const u8, len)
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then. The heap's own
    // (`HostHeap::buffer_ranges`), so they go with it.
    let mut kept = host.buffer_ranges.lock().unwrap_or_else(|e| e.into_inner());
    let (passes, ranges) = &mut *kept;
    // The form the ranges are kept in, asked once a pass: the spans kept as
    // the slots change, or made from every slot's range below
    // (`VICTORY_INDEX_HEAP_SPANS`, [`heap_sweep`]). A switch while the title
    // runs carries every range over to the other form here.
    ranges.select(heap_sweep::index_heap_spans());
    let changed = host.buffer_changes();
    let all = *passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread());
    let slots = if all {
        ranges.clear();
        host.buffer_slots()
    } else if heap_spread() {
        // The written ones, and this pass's part of the others.
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        ranges.forget_part(part);
        let mut slots = host.buffer_slots_of(part, parts);
        slots.extend(changed);
        // A slot of this part written since is in both: looked at once
        // (Pyxasis, Kajcsi).
        slots.sort_unstable();
        slots.dedup();
        slots
    } else {
        changed
    };
    *passes += 1;
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    let bound = crate::descriptor::host::bound_buffer_refresh();
    let look = |index: u32| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let handle = heap.handle(index)?;
        let view = host.mirror_for_pass(index, handle)?;
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find; with `VICTORY_BOUND_BUFFER_REFRESH=1`
        // the very copy and range it was made from, while it holds them.
        let bound = if bound { host.bound_buffer(index, handle) } else { None };
        let (shadow, address, len) = match bound {
            Some(bound) => bound,
            None => crate::descriptor::host::buffer_copy(&view)?,
        };
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        Some(((shadow, address, address + len), written))
    };
    // Some slots at a time, on several threads.
    const AT_A_TIME: usize = 256;
    let parts: Vec<&[u32]> = slots.chunks(AT_A_TIME).collect();
    let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
    crate::land::each_view(false, parts.len(), &|n| {
        let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index))).collect();
        // (After each piece while the device lives: a cheap query.)
        if alive
            && let Some(why) = crate::descriptor::host::device_removed()
            && !GONE.swap(true, Ordering::Relaxed)
        {
            let last: Vec<String> = parts[n]
                .iter()
                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                .map(|s| s.chars().take(200).collect())
                .collect();
            tracing::error!(why, "the host device went while buffer views of the heap were made; perhaps one of: {last:#?}");
            crate::host::log_removal_context();
        }
        let _ = found[n].set(looked);
    });
    for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
        let range = shows.map(|(range, written)| {
            if written {
                unordered.push(range.clone());
            }
            range
        });
        ranges.set(index, range);
    }
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Per host copy, the span its picked views cover: made from every slot's
    // range, or as kept with the slots ([`heap_sweep`]). (The heap's ranges
    // stay locked while they are read, to the refreshes' list below.)
    let spans = ranges.spans();
    let (views, copies) = (spans.views(), spans.copies());
    let bytes: u64 = spans.iter().map(|s| s.2 - s.1).sum();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static WHOLE: std::sync::Mutex<Option<std::collections::HashMap<usize, u64>>> = std::sync::Mutex::new(None);
    let mut whole = WHOLE.lock().unwrap_or_else(|e| e.into_inner());
    let whole = whole.get_or_insert_with(Default::default);
    let mut found = Vec::with_capacity(copies);
    for (shadow, from, to) in spans.iter() {
        if shadow.unwatched() {
            // By the copy's number: a copy made where one let go was
            // (`shadow::let_go_idle`) has never been refreshed.
            let key = shadow.id() as usize;
            // `VICTORY_UNWATCHED_FRAMES` sets the interval (1: every frame).
            static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
            let every = *EVERY.get_or_init(|| {
                std::env::var("VICTORY_UNWATCHED_FRAMES")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1)
            });
            match whole.get(&key) {
                Some(&last) if frame < last + every => continue,
                _ => {
                    whole.insert(key, frame);
                }
            }
        }
        found.push((shadow.clone(), *from, (*to).min(*from + shadow.left(*from))));
    }
    drop(spans);
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies,
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        // The per-list maps keep their room (emptied: what they held goes as
        // it did); everything else starts as made. A list is reset and fills
        // its maps again many times a second (list review RC-4).
        let mut fresh_tables = std::mem::take(&mut self.fresh_tables);
        let mut direct_ready = std::mem::take(&mut self.direct_ready);
        let mut root_srv_slots = std::mem::take(&mut self.root_srv_slots);
        let mut root_uav_slots = std::mem::take(&mut self.root_uav_slots);
        // (The far tables it bound go back here, as the drop below would
        // give them back.)
        let mut far_held = std::mem::take(&mut self.far_held);
        crate::descriptor::release_far(&far_held);
        far_held.clear();
        fresh_tables.clear();
        direct_ready.clear();
        root_srv_slots.clear();
        root_uav_slots.clear();
        *self = State::default();
        self.fresh_tables = fresh_tables;
        self.direct_ready = direct_ready;
        self.root_srv_slots = root_srv_slots;
        self.root_uav_slots = root_uav_slots;
        self.far_held = far_held;
        self.pipeline = pipeline as usize;
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        let same = self.pipeline == pipeline as usize;
        self.pipeline = pipeline as usize;
        // A mask in force: ended here with `VICTORY_SAMPLE_MASK_RESET`, else
        // carried over to this pipeline's draws as before ([`mask_reset`]).
        if self.pixel_mask.is_some() {
            mask_reset::pipeline_over_mask(self.mask_drawn.get(), same);
            if mask_reset::on() {
                self.pixel_mask = None;
            } else {
                self.mask_carried = true;
            }
        }
    }

    /// Whether a dispatch with the pipeline set now is dropped before it
    /// records anything into the host list: a shader of
    /// `VICTORY_SKIP_PIPELINES` (the launcher's ray-tracing list), or a
    /// stage of the structure builder while it is not allowed at all
    /// ([`State::dispatch`] and [`State::execute_indirect`] return first
    /// thing for both). With the builder allowed its stages count as
    /// recording, whether they run or not (`crate::barrier_idle`).
    pub(crate) fn drops_early(&self) -> bool {
        let pipeline = self.pipeline as This;
        #[cfg(any(feature = "diagnostics", feature = "harness"))]
        if crate::pipeline::is_skipped(pipeline) {
            return true;
        }
        crate::pipeline::is_builder(pipeline) && !crate::pipeline::builder_allowed()
    }

    /// Whether a draw with the pipeline set now can store to memory through
    /// its shaders (`crate::quiet_waits`); `None` while that is not known.
    pub(crate) fn draws_write(&self) -> Option<bool> {
        crate::pipeline::shaders_write(self.pipeline as This)
    }

    /// `OMSetSampleMaskX(mask)`: the mask the later draws are made under, as
    /// the pixels of each quad it keeps (`victory_shader::emit::quad_pixels`).
    pub(crate) fn set_sample_mask(&mut self, mask: u64) {
        self.pixel_mask = victory_shader::emit::quad_pixels(mask);
        self.mask_drawn.set(false);
        self.mask_carried = false;
        if self.pixel_mask.is_some() {
            mask_reset::mask_set();
        }
    }

    /// The host pipeline for a graphics draw, and whether it is the masked
    /// twin: the one for the bound formats (`crate::pipeline::host_pipeline_for`),
    /// or under a sample mask that leaves pixels out its masked twin once that
    /// is made (the title's pipeline draws every pixel meanwhile). Part 3's P9,
    /// from trustno1-coder/VIctory-NVIDIA 0938dd9 and another fork (both GPL-3.0).
    fn graphics_pipeline<'a>(&self) -> Option<(&'a HostPipeline, bool)> {
        let p = crate::pipeline::host_pipeline_for(self.pipeline as This, &self.target_formats)?;
        if self.pixel_mask.is_none() {
            return Some((p, false));
        }
        match crate::pipeline::host_pipeline_masked(self.pipeline as This, &self.target_formats) {
            Some(masked) => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        "a draw under a sample mask is drawn with a pixel shader that discards the pixels the mask leaves out (VICTORY_SAMPLE_MASK=0: every pixel)"
                    );
                });
                self.mask_drawn.set(true);
                if self.mask_carried {
                    mask_reset::carried();
                }
                Some((masked, true))
            }
            None => {
                // (Drawn whole although under a mask: no pixel shader to
                // discard with, or its masked twin not made yet.)
                #[cfg(feature = "diagnostics")]
                mask_reset::unmasked(crate::pipeline::has_pixel_shader(self.pipeline as This));
                Some((p, false))
            }
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
        crate::host::warm::offer(self.heaps[0]);
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        set(self.roots(compute), slot, Root::View(address));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            *slot = VertexView::default();
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        self.index = view.copied().unwrap_or_default();
    }

    /// Render targets and depth, set on the host list at once, unless it has
    /// the same ones already: the title sets the same targets again and
    /// again, each time a host view per target and a call of the driver
    /// (25,662 times in a frame of another fork). `VICTORY_BIND_CACHE=0`
    /// sets them every time.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.targets.clear();
        let mut views = Vec::with_capacity(handles.len());
        let mut keys = Vec::with_capacity(handles.len());
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record))
        });
        // The formats of the host views, for the draws' pipelines (before
        // the bind cache below, which can return early).
        let mut formats = [0u32; 9];
        for (i, (texture, desc)) in views.iter().take(8).enumerate() {
            formats[i] = bound_format(*texture, desc.as_ref().map(|d| d.Format));
        }
        if let Some((texture, record)) = dsv.as_ref() {
            formats[8] = bound_format(Some(*texture), record.depth_desc().as_ref().map(|d| d.Format));
        }
        self.target_formats = formats;
        let now = (keys, dsv.as_ref().map(|(texture, record)| (texture.as_raw() as usize, record.key())));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("VICTORY_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref() == Some(&now)
        {
            return;
        }
        self.host_targets = Some(now);
        let rtvs: Vec<_> = views.iter().map(|(texture, desc)| host.rtv(*texture, desc.as_ref())).collect();
        let dsv = dsv.map(|(texture, record)| host.dsv(texture, record.depth_desc().as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if scissor_test() {
            // The experiment: every rectangle the title sets is widened to
            // the largest target there is, so nothing is cut by one. What
            // the listing shows (`op_text`) stays the title's own.
            let full = RECT {
                left: 0,
                top: 0,
                right: 16384,
                bottom: 16384,
            };
            crate::draw::scissors(list, &vec![full; rects.len()]);
            return;
        }
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the tables made in
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list is reset.
    /// shortcut: the render target views are made again from the handles'
    /// descriptors as they are now, not as they were when the title set
    /// the targets (a descriptor rewritten in between names another view).
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        self.host_targets = None;
        if self.targets_set {
            let handles = std::mem::take(&mut self.target_handles);
            self.set_targets(list, &handles, self.depth_handle);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`victory_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use victory_shader::emit::{USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS};
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        // All of every group, unless the dispatch says otherwise.
        if kind == victory_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        // The pixels of each quad a masked pixel shader keeps (all four
        // without a mask; part 3's P9).
        if kind == victory_shader::emit::USER_PIXEL_MASK {
            return self.pixel_mask.unwrap_or(0xf);
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, `root_srv_table`).
            // shortcut: found again here, not taken from the list's slot.
            // (As a root shader resource view finds it, `VICTORY_STREAM_BOUND`
            // or not: asked without a length, it made the cell's whole window
            // beside a bounded stream's. Windows begin on 64 KiB, so either
            // copy gives the same bytes; a root UAV's address in a title
            // buffer finds the buffer's copy either way.)
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::streams::find_stream_again(address).map_or(0, |s| {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    ((s.gpu(address) - base) & 15) as u32
                }),
                _ => 0,
            };
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "a shader reads a host value this build does not know");
            return 0;
        }
        let address = self.view_address(compute, slot, dword);
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                let view = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                    _ => None,
                };
                tracing::warn!(slot, dword, ?view, "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
        room: &mut Scratch,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        // (Empty, or emptied here: `bind_scratch`.)
        let Scratch { addresses, written, constants, .. } = room;
        addresses.clear();
        written.clear();
        constants.clear();
        // (What it may write: its root views of unordered access.)
        written.extend(
            t.used
                .iter()
                .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
                .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => None,
                }),
        );
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(victory_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        // (A walk of the structures, for the standing line of
        // `VICTORY_RT_NATIVE`; counted only once its calls named an extent.)
        if use_ == crate::memory::Use::Reads {
            crate::extents::walked(!compute);
        }
        crate::memory::ready(list, heap, addresses, written, constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        #[cfg(any(feature = "diagnostics", feature = "harness"))]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some((p, masked)) = self.graphics_pipeline() else {
            return false;
        };
        self.masked_bound = masked;
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("a rectangle pipeline drawn with another topology");
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = &list.list;
        // Vertex buffers the input layout reads.
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        let mut count = 0;
        for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
            if p.slots & 1 << slot == 0 {
                continue;
            }
            count = slot + 1;
            if v.address == 0 || v.size == 0 {
                continue;
            }
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                continue;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            *view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                StrideInBytes: v.stride,
            };
        }
        // SAFETY: an open list; the views name live host buffers.
        unsafe {
            if count > 0 {
                l.IASetVertexBuffers(0, Some(&views[..count]));
            }
        }
        if indexed {
            let v = self.index;
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
        }
        const RENDER_TARGET: u32 = 0x4;
        for &t in &self.targets {
            crate::list::ensure_state_as(list, t as This, RENDER_TARGET, crate::list::Use::Target);
        }
        if self.depth != 0 {
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(self.depth as This, false, true);
            // A view that writes neither plane keeps the texture readable:
            // the depth read state, together with the shader read states
            // if this draw's shaders read the same texture (the write state
            // put it out of the state those views need, and a move to it
            // and back for every such draw).
            let state = if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            };
            crate::list::ensure_state_as(list, self.depth as This, state, crate::list::Use::Depth);
        }
        true
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        use crate::slow_calls::{Part, part};
        // (Timed with its parts with `VICTORY_SLOW_CALLS`.)
        let _bind = part(Part::Bind);
        let l = &list.list;
        // Textures picked by index, before anything asks for them.
        self.early_textures(list, p, compute);
        // A texture detiled on the card since the last bind (an upload for
        // a copy, or the ones just above) set the shader's own compute root
        // signature and pipeline (`crate::texture::card`).
        if list.card_state.swap(false, Ordering::Relaxed) {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!("a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let _set = part(Part::SetPipeline);
            let heaps: Vec<Option<ID3D12DescriptorHeap>> = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .filter_map(|&h| crate::descriptor::heap(h as This).host())
                .map(|h| Some(h.heap.clone()))
                .collect();
            heaps.iter().flatten().for_each(|h| list.keep(h));
            // SAFETY: an open list and shader-visible heaps.
            unsafe { l.SetDescriptorHeaps(&heaps) };
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`).
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            let _set = part(Part::SetPipeline);
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
            // Its root arguments are undefined until set.
            self.set_roots[usize::from(compute)].reset(root);
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            let _set = part(Part::SetPipeline);
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, &p.pso, &p.root);
        }
        for stage in &p.stages {
            let t = stage.translated();
            STORES.set(t.stores);
            #[cfg(feature = "diagnostics")]
            DECLARING.set(self.pipeline);
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            let made = {
                let _tables = part(Part::Tables);
                self.tables(list, &t.used, &t.host.root_indexed_views, &t.host.half_views, compute)
            };
            STORES.set(true);
            #[cfg(feature = "diagnostics")]
            DECLARING.set(0);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!("a draw whose descriptor table found no free slots is dropped");
                #[cfg(feature = "diagnostics")]
                NO_SLOTS.add(1);
                return false;
            }
            if stage.shader.ambient.is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                // The list state's room, or new vectors as before.
                let kept = bind_scratch();
                let mut room = if kept { std::mem::take(&mut self.scratch) } else { Scratch::default() };
                let ready = {
                    let _memory = part(Part::Memory);
                    self.memory_ready(list, t, compute, use_, &mut room)
                };
                if kept {
                    let filled = [!room.addresses.is_empty(), !room.written.is_empty(), !room.constants.is_empty()];
                    BOUND[2].add(filled.iter().filter(|&&f| f).count() as u64);
                    self.scratch = room;
                }
                let Some(ready) = ready else {
                    once!("a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                if self.root_words_new(compute, param, values) {
                    // SAFETY: an open list; `values` covers the parameter.
                    unsafe {
                        if compute {
                            l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                        } else {
                            l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                        }
                    }
                }
            }
            // (To the end of the stage.)
            let _root_views = part(Part::RootViews);
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == victory_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory
                            && self.root_new(compute, param, m.directory)
                        {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, m.directory);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, m.directory);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            Some(gpu) if !self.root_new(compute, param, gpu) => {}
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "a shader reads a root view the title did not set");
                        // A table left unset is undefined: a null view.
                        if tabled && !self.root_srv_table(list, None, param, compute, false) {
                            return false;
                        }
                        continue;
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(victory_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = root_view(list, address, srv) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            victory_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    if !self.root_new(compute, param, gpu) {
                        continue;
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if slot == victory_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory
                        && self.root_new(compute, param, m.faults)
                    {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, m.faults);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, m.faults);
                            }
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
        }
        // A texture this bind uploaded was detiled on the card, whose shader
        // replaced the pipeline, and the compute root signature with a
        // dispatch's root arguments (`crate::texture::card`): bound again.
        // Its uploads are recorded by now, so that binding records none.
        if list.card_state.swap(false, Ordering::Relaxed) {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
            return self.bind(list, p, compute);
        }
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `VICTORY_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`VICTORY_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("VICTORY_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!("a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a).min(limit);
            s.refresh(list, a, len);
            if writes {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(a, len, self.pipeline);
                s.shader_writes(list, a, len);
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!("a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            if !self.root_new(compute, param, gpu) {
                return true;
            }
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let index = match self.root_uav_slots.get(&key) {
            // (Through the reference the list's slots hold: none taken and
            // dropped again for it, an atomic on a line every recording
            // thread binding the same buffer writes.)
            Some((index, shadow)) => {
                if let (Some(a), Some(s)) = (address, shadow) {
                    ready(a, s);
                }
                *index
            }
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = take_slots(&mut self.dynamic, &mut self.block, key.0, host, 1) else {
                    return false;
                };
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`victory_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                if let Some((a, s)) = &shadow {
                    ready(*a, s);
                }
                index
            }
        };
        let handle = host.gpu_handle(index);
        if !self.root_new(compute, param, handle.ptr) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, given back with the list's
    /// others. False if no slot could be had or no view heap is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        // A view that begins early is another view than one that does not
        // (title addresses stay below bit 63).
        let key = (
            std::ptr::from_ref(heap) as usize,
            address.unwrap_or(0) | u64::from(biased) << 63,
        );
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        let refresh = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| s.refresh(list, a, s.left(a));
        let index = match self.root_srv_slots.get(&key) {
            // (Through the reference the list's slots hold, as `root_uav`.)
            Some((index, shadow)) => {
                if let (Some(a), Some(s)) = (address, shadow) {
                    refresh(a, s);
                }
                *index
            }
            None => {
                // (The slot keeps the copy found now, and its view that
                // copy's range, whatever a later ask of the address would
                // find: `VICTORY_STREAM_BOUND` may end it elsewhere.)
                let shadow = address.and_then(|a| crate::shadow::streams::find_stream(a).map(|s| (a, s)));
                let Some(index) = take_slots(&mut self.dynamic, &mut self.block, key.0, host, 1) else {
                    return false;
                };
                self.root_srv_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                match &shadow {
                    Some((a, s)) => {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let offset = s.gpu(*a) - base;
                        if biased {
                            // From the 16 bytes below; the shader adds the
                            // rest (`victory_shader::emit::USER_VIEW_BIAS`).
                            let bias = offset & 15;
                            host.raw_at(index, &s.buffer, offset - bias, s.left(*a) + bias);
                        } else if offset.is_multiple_of(16) {
                            host.raw_at(index, &s.buffer, offset, s.left(*a));
                        } else {
                            // Raw views start on 16 bytes; one from the
                            // aligned start would shift every read.
                            once!(
                                address = format_args!("{a:#x}"),
                                "a root SRV not on 16 bytes reads zeros"
                            );
                            host.null_raw_at(index);
                        }
                    }
                    None => host.null_raw_at(index),
                }
                if let Some((a, s)) = &shadow {
                    refresh(*a, s);
                }
                index
            }
        };
        let handle = host.gpu_handle(index);
        if !self.root_new(compute, param, handle.ptr) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let _pass = crate::slow_calls::part(crate::slow_calls::Part::HeapBuffers);
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                crate::descriptor::with_heap(at, |heap| heap.host().map(|host| heap_buffer_pass(heap, host, frame)))
                    .flatten()
                    .unwrap_or_default()
            });
        } else {
            for (shadow, from, to) in heap_buffer_pass(heap, host, frame) {
                shadow.refresh(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        self.heap_textures(list, heap, host);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. The uploads are recorded into `list` ahead
    /// of the draw being bound, as the world's pass records them.
    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let bake = bake_ms > 0 && p.stages.iter().any(|s| bake_shader(&s.shader));
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        // Looked at before it is swapped: every draw asks, on many threads,
        // and only the first of a frame needs to write the shared line.
        let first =
            FRAME.load(Ordering::Relaxed) != frame && FRAME.swap(frame, Ordering::Relaxed) != frame;
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
        let budget = if bake && left > 0 {
            // What a bake may read must be there now: up to 2 GiB.
            (left, 2 << 30, true)
        } else if first && early_ms > 0 {
            (early_ms, 64 << 20, false)
        } else {
            return;
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        let bake = bake && left > 0;
        if bake && !first && bake_exact() {
            let (writes, noted) = host.texture_news();
            if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                return;
            }
        }
        let n = EARLY_TEXTURE_PASSES[usize::from(bake)].fetch_add(1, Ordering::Relaxed) + 1;
        if bake && n.is_power_of_two() {
            let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
            tracing::info!(
                frame,
                bakes = n,
                queued_at_the_last_pass = slots,
                due_at_the_last_pass = due,
                uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                "a draw of the title's decoration bake: textures picked by index are uploaded first (VICTORY_BAKE_TEXTURES_MS=0: not)"
            );
        }
        let _pass = crate::slow_calls::part(crate::slow_calls::Part::EarlyTextures);
        let began = std::time::Instant::now();
        PASS_BUDGET.set(Some(budget));
        crate::texture::BAKING.set(bake && bake_exact());
        self.heap_textures(list, heap, host);
        crate::texture::BAKING.set(false);
        PASS_BUDGET.set(None);
        if bake {
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
        }
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `VICTORY_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all; the rest waits for later lists and frames.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `VICTORY_HEAP_TEXTURES=0` turns it off.
    fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
    ) {
        Self::heap_textures_in(Some(list), heap, host);
    }

    /// [`State::heap_textures`] recording into `list`; without one, ahead of
    /// the lists on a thread of ours (`VICTORY_HEAP_PASS_AHEAD`,
    /// [`heap_ahead`]): a slot whose way needs a list is left, still due, to
    /// the next run in one, and what a run in a list does before its slots
    /// is left to those runs.
    fn heap_textures_in(
        list: Option<&HostList>,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return;
        }
        let ahead_mode = list.is_none();
        // A run in a list stops the run ahead and waits for it (at most a
        // millisecond); counted until it ends.
        let mut in_list = list.map(|_| heap_ahead::ListRun::begin(heap));
        let _pass = list.map(|_| crate::slow_calls::part(crate::slow_calls::Part::HeapTextures));
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `VICTORY_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => staging_budget_per_frame(memory.map(|[budget, ..]| budget)),
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        let mut room = crate::resource::room(memory);
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        let mut refused = 0;
        // Textures made from their small levels this pass for want of room
        // (`resource::make_small`), at most `SMALL_PER_PASS`.
        let mut small_made = 0u32;
        // (Ahead of the lists none of this: the runs in lists do it as often
        // as before, `heap_ahead`.)
        if !ahead_mode {
            if !room {
                HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed);
                once!("textures picked by index: the card has no room for more; they wait");
            }
            // Room again: the slots held back while the card was full are due
            // now (`full_card_pass`).
            if room {
                host.texture_slots_room(frame);
                // And the textures made small for want of room get their levels,
                // a part each pass (their copies are made at the next pass).
                crate::resource::grow_small(GROW_PER_PASS);
            } else if crate::resource::grow_room(memory)
                && let Some(free) = crate::pool::texture_room().checked_sub(GROW_KEEP_FREE).filter(|&f| f > 0)
            {
                // No room on the card, but blocks of the texture pool that are
                // the card's already stand partly free (the source's run lt6:
                // 1.5 GB of 4.5 GB, for minutes): copies grown there take no more
                // of it. Only under `VICTORY_GROW_PERCENT` of the budget.
                crate::resource::grow_small(free.min(GROW_PER_PASS));
            }
            // Slots whose texture's memory the runtime mapped, unmapped or
            // wrote since the last pass are due again.
            host.texture_slots_remapped(frame);
            host.texture_slots_short(frame);
            // The slots of textures whose first level with memory (levels on
            // demand), or whose host copy for one with more levels, changed since
            // the last pass are made again from it; those whose new view's upload
            // has run are made from that.
            host.texture_views_remade();
            host.texture_slots_flip();
            // And with room, the textures whose upload left a held level
            // without the card's memory are uploaded again.
            if room {
                host.texture_slots_waiting(frame);
            }
        }
        let baking = crate::texture::BAKING.get();
        // (And with `queue_due_known`, what the queue knew of each, `known`;
        // else none, and each is asked at its turn.)
        let due_known = queue_due_known();
        let take = |frame: u64, max: usize| {
            if due_known {
                host.texture_slots_due_known(frame, max)
            } else {
                let (due, census) = host.texture_slots_due(frame, max);
                (due, Vec::new(), census)
            }
        };
        let (mut due, mut known, census) = take(frame, if baking { 1 << 16 } else { 4096 });
        // (Those that are due later after all that are due.)
        let on_time = due.len();
        if baking {
            let taken: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
            static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
            let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
            let (ahead, ahead_known, _) = take(frame + BAKE_AHEAD[usize::from(again)], 1 << 16);
            let mut ahead_known = ahead_known.into_iter();
            for slot in ahead {
                let knew = ahead_known.next().flatten();
                if !taken.contains(&slot.0) {
                    due.push(slot);
                    if due_known {
                        known.push(knew);
                    }
                }
            }
        }
        match in_list.as_mut() {
            Some(run) => run.took(on_time),
            None => heap_ahead::took(on_time),
        }
        if !ahead_mode {
            HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
            for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
                count.store(now, Ordering::Relaxed);
            }
            // Where the card's memory is, and what the due slots would need
            // (`VICTORY_CARD_ACCOUNTING=1`; a line when the card first has no
            // room, and every five seconds after it).
            Self::card_accounting(heap, host, frame, room);
        }
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        // `VICTORY_RELOOK_MS` (20,000 unless said; 4,000 before): at 4,000 the
        // opening cutscene's 4 frames a second looked at its ~20,000 slots
        // waiting for their memory every 16 frames, thousands of queries
        // a second and most of the pass's time, while slots never looked
        // at waited. The runtime's mappings already make a slot due
        // (`texture_slots_remapped`); these looks are only for what that
        // does not tell.
        static RELOOK_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let relook = *RELOOK_MS.get_or_init(|| {
            std::env::var("VICTORY_RELOOK_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(20_000)
        });
        let most = (relook / took).clamp(16, 1024);
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        // 250 ms unless `VICTORY_TEXTURE_STAGE_MS` says; with
        // `VICTORY_TEXTURE_STAGE_SHORT` and none said, 6 ms and more with a
        // backlog once the world has settled ([`stage_time`]).
        static SPAN_MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked_ms =
            *SPAN_MS.get_or_init(|| std::env::var("VICTORY_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes (and, outside the
        // short time, the time) until it drains; `VICTORY_TEXTURE_CATCHUP=0` keeps the
        // plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let backlog = catchup && on_time >= 1024;
        // (Asked at every run, the switch on or not: it follows the world
        // from frame to frame.)
        let settled = stage_time::world_settled(frame);
        let short = asked_ms.is_none() && settled && stage_time::short();
        let span = if short {
            stage_time::span(census[1])
        } else {
            let ms = asked_ms.unwrap_or(250);
            std::time::Duration::from_millis(if backlog { ms * 3 } else { ms })
        };
        let per_frame = if backlog { per_frame * 3 } else { per_frame };
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // A frame's runs of the pass (its own and the early one, not those
        // before a bake) within `VICTORY_TEXSPK_PASS_MS` together
        // ([`texspk_pass_ms`]).
        // (Not a run ahead of the lists: it has a time of its own, and is
        // stopped by a run in a list.)
        let frame_pass = !baking && !PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake) && !ahead_mode;
        let capped = texspk_pass_ms().filter(|_| frame_pass);
        let span = match capped {
            Some(cap) => {
                if PASS_FRAME.swap(frame, Ordering::Relaxed) != frame {
                    PASS_FRAME_NANOS.store(0, Ordering::Relaxed);
                }
                pass_span_left(span, cap, PASS_FRAME_NANOS.load(Ordering::Relaxed))
            }
            None if ahead_mode => span.min(heap_ahead::SPAN),
            None => span,
        };
        let began = std::time::Instant::now();
        BAKE_SERVED.store(0, Ordering::Relaxed);
        let mut served = true;
        let mut tells = Tells { host, told: Vec::with_capacity(Tells::BATCH) };
        use crate::descriptor::host::Told;
        // This heap's slots in [`HOT`].
        let heap_key = std::ptr::from_ref(host) as usize;
        let mut known = known.into_iter();
        // (What it took and did not get to is left in `due`, for the frame
        // line.)
        let mut due = due.into_iter();
        // (Each slot's time by how it ended, for the frame line.)
        use heap_outcomes::Outcome;
        let mut slots = heap_outcomes::Slots::new(ahead_mode);
        for (index, write) in due.by_ref() {
            let knew = known.next();
            // (Ahead of the lists: one left to a run in a list before is
            // passed over until such a run has been.)
            if ahead_mode && heap_ahead::left_before(index, write) {
                continue;
            }
            slots.turn();
            if SPENT.load(Ordering::Relaxed) >= bytes_at_most
                || began.elapsed() > span
                || (ahead_mode && heap_ahead::stopped())
            {
                served = false;
                break;
            }
            // Ahead of the lists, a slot past the host heap is left to a run
            // in a list (it makes no host slot of it, and tells it as such).
            if ahead_mode && index >= host.count() {
                heap_ahead::leave(index, write);
                slots.ended(Outcome::Left);
                continue;
            }
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again.
            // `VICTORY_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            // What the queue knew of it when the slots due were taken
            // (`queue_due_known`), while its marks say it holds the write
            // handed out still; else asked now.
            let checked = match knew {
                Some(knew) if host.texture_slot_write(index) == Some(write) => knew,
                _ => host.texture_slot_checked(index),
            };
            // (A slot uploaded partly mapped and looked at again,
            // `VICTORY_RECHECK_PARTLY`, found changed: uploaded again with
            // no more of its memory mapped.)
            let mut changed_in_place = false;
            if let Some((at, len, print, looks, uploaded, mapped)) = checked {
                // Of one uploaded partly mapped: its mapping as it was too.
                let same_mapping = mapped == 0 || crate::texture::mapped_bytes(at as *const u8, len as usize) == mapped;
                // (`VICTORY_HEAP_RECHECK_JOURNAL`: the write journal first,
                // for one uploaded whole; the fingerprint where it found a
                // write or was not asked, [`recheck_journal`].)
                let same = same_mapping && {
                    let look = if mapped == 0 { recheck_journal::look(at, len, print) } else { recheck_journal::Look::NotAsked };
                    match look {
                        recheck_journal::Look::Unchanged => true,
                        look => {
                            let same = heap_outcomes::fingerprint(at, len) == print;
                            if same {
                                look.confirmed(at, len, print);
                            }
                            same
                        }
                    }
                };
                if same {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    slots.ended(Outcome::Unchanged);
                    // A slot found changed lately is looked at every frame
                    // (`VICTORY_RECHECK_HOT=1`, [`hot`]).
                    let (wait, looks) = next_look_at(hot(heap_key, index, frame), looks, at);
                    tells.tell(index, write, match wait {
                        Some(wait) => Told::Recheck(frame + wait, (at, len, print, looks, uploaded, mapped)),
                        // One partly mapped waits for more of it, as before.
                        None => Told::Done((mapped != 0).then_some((frame + 1, mapped))),
                    });
                    continue;
                }
                // Found changed: uploaded again, by a run in a list. Ahead of
                // the lists it is left to one before anything is noted of the
                // change (that run looks again and notes it).
                if ahead_mode {
                    heap_ahead::leave(index, write);
                    slots.ended(Outcome::Left);
                    continue;
                }
                changed_in_place = mapped != 0;
                heap_outcomes::recheck_changed();
                if recheck_soon() {
                    again_in = 1;
                }
                hot_note(heap_key, index, frame);
                painted_note(at);
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                if n < 200 || n.is_multiple_of(1000) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    tracing::warn!(
                        first_level = first,
                        blocks_shown_elsewhere = elsewhere.len(),
                        slot = index,
                        address = format_args!("{at:#x}"),
                        bytes = len,
                        frames_after_upload = frame.saturating_sub(uploaded),
                        looks,
                        changed = n + 1,
                        "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                    );
                }
            }
            let mut partly = None;
            let mut there = None;
            if let Some(View::Placed(false, resource, desc)) = heap.handle(index).and_then(crate::descriptor::view) {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(&desc);
                let len = crate::resource::placed_bytes_from(&resource, first).unwrap_or(1);
                // On a full card, one that can only be refused is refused
                // before its memory is asked for, as below
                // ([`full_refuse_early`]).
                if !room && full_refuse_early() && refused_before_looking(host.made(index), &resource, small_made, memory) {
                    refused += 1;
                    slots.ended(Outcome::NoRoom);
                    if full_card_pass() {
                        tells.tell(index, write, Told::Held(frame + most));
                        if refused > 1024 {
                            break;
                        }
                    } else if refused > 256 {
                        break;
                    }
                    continue;
                }
                let mapped = crate::texture::mapped_bytes(address as *const u8, len as usize);
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    // Streamed out: what the slot showed is let go.
                    host.texture_slot_gone(index);
                    tells.tell(index, write, Told::Later(frame, most));
                    slots.ended(Outcome::Unmapped);
                    continue;
                }
                host.texture_slot_here(index);
                there = Some(mapped);
                if mapped < len {
                    if !changed_in_place && mapped <= host.texture_slot_mapped(index) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        tells.tell(index, write, Told::Later(frame, most));
                        slots.ended(Outcome::Waiting);
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some((address, len, mapped));
                }
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = heap.handle(index).and_then(crate::descriptor::view)
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                tells.tell(index, write, Told::Done(None));
                slots.ended(Outcome::HostsOwn);
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `VICTORY_REUPLOAD_WHEN_FULL=0`: refused, as
            // before.
            if !room {
                // (Ahead of the lists: refused, held or made small by a run in
                // a list, as before.)
                if ahead_mode {
                    heap_ahead::leave(index, write);
                    slots.ended(Outcome::Left);
                    continue;
                }
                let has_its_texture = reupload_when_full()
                    && heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle));
                // A new texture the title fills is made from its small
                // levels instead of waiting (`VICTORY_SMALL_WHEN_FULL`,
                // `resource::make_small`): its slot shows it, blurred, not
                // the neutral texture or the texture it showed before; it
                // grows when there is room.
                let small = !has_its_texture && make_small_for(heap, index, &mut small_made, memory);
                if !has_its_texture && !small {
                    refused += 1;
                    slots.ended(Outcome::NoRoom);
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        tells.tell(index, write, Told::Held(frame + most));
                        if refused > 1024 {
                            break;
                        }
                    } else if refused > 256 {
                        break;
                    }
                    continue;
                }
                if has_its_texture {
                    let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_multiple_of(500) {
                        tracing::info!(
                            so_far = n,
                            slot = index,
                            "a texture already on the card is brought up to date although the card has no room for new ones"
                        );
                    }
                }
            }
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let shows_other = !baking
                && crate::resource::held_only()
                && heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && crate::descriptor::host::show_after()
                && heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle));
            // Ahead of the lists the view is only read: the slot is made from
            // it where its way turns out to need no list (`at_once`), and else
            // by the run in a list it is left to, which makes it as before.
            let mirror_later = ahead_mode && !shows_other && !late;
            let view = heap.handle(index).and_then(|handle| {
                if shows_other || late || mirror_later {
                    crate::descriptor::view(handle)
                } else {
                    host.mirror(index, handle, true)
                }
            });
            let at_once = || {
                if (late || mirror_later) && let Some(handle) = heap.handle(index) {
                    let _ = host.mirror(index, handle, true);
                }
            };
            let placed = view.as_ref().and_then(crate::descriptor::host::placed_texture);
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once();
                    tells.tell(index, write, Told::Done(None));
                    slots.ended(Outcome::NoTexture);
                    continue;
                }
            };
            let texture = crate::resource::host_resource(resource);
            let title_fills = texture.is_some_and(crate::texture::title_written);
            if !title_fills {
                at_once();
                // a render target, a depth or unordered access texture: the host's own
                tells.tell(index, write, Told::Done(None));
                slots.ended(Outcome::HostsOwn);
                continue;
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let tabled = crate::texture::is_staged(resource);
            // The host copy holds these very bytes: nothing to upload.
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            // What the queue is told of an uploaded slot: looked at again by
            // fingerprint, its whole span (`whole_span`) or, uploaded partly
            // mapped with `VICTORY_RECHECK_PARTLY=1`, what was mapped of it
            // with those bytes; else `again`, as before.
            let recheck = |again: Option<(u64, u64)>, whole_span: Option<(u64, u64)>| {
                let (span, mapped) = match partly {
                    Some((at, len, mapped)) if crate::descriptor::host::recheck_partly() => (Some((at, len)), mapped),
                    Some(_) => (None, 0),
                    None => (whole_span, 0),
                };
                match span.filter(|_| heap_recheck()) {
                    Some((at, len)) => {
                        let print = heap_outcomes::fingerprint(at, len);
                        // (And its mark in the write journal, with
                        // `VICTORY_HEAP_RECHECK_JOURNAL`; not for one
                        // uploaded partly mapped, which it is not asked of.)
                        if mapped == 0 {
                            recheck_journal::noted(at, len, print);
                        }
                        Told::Recheck(frame + again_in, (at, len, print, 0, frame, mapped))
                    }
                    None => Told::Done(again),
                }
            };
            let same = !tabled && crate::texture::unchanged(resource, first);
            if same {
                // Its bytes are in, or on the way there in a list before: the
                // slot shows them after that list's upload, which takes a list
                // (ahead of the lists, left to a run in one).
                let after = late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource);
                if after && ahead_mode {
                    heap_ahead::leave(index, write);
                    slots.ended(Outcome::Left);
                    continue;
                }
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                if shows_other && let Some(handle) = heap.handle(index) {
                    let _ = host.mirror(index, handle, true);
                }
                if after {
                    // (A list: only ahead of the lists is there none.)
                    if let Some(list) = list
                        && let Some(handle) = heap.handle(index)
                    {
                        host.texture_slot_show_after(list, index, handle);
                    }
                } else {
                    at_once();
                }
                let again = partly.map(|(_, _, mapped)| (frame + 1, mapped));
                let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                tells.tell(index, write, recheck(again, memory));
                slots.ended(Outcome::Same);
                continue;
            }
            // An upload, into the list or ahead of the lists on a queue of its
            // own, and what is shown or flipped with it: ahead of the lists
            // (`heap_ahead`) left to a run in a list, before any of it is
            // begun. Nothing is uploaded or sent from there.
            if ahead_mode {
                heap_ahead::leave(index, write);
                slots.ended(Outcome::Left);
                continue;
            }
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                if let Some(handle) = heap.handle(index) {
                    host.texture_slot_show_ahead(job, index, handle);
                }
                if let Taken::New(job) = ahead {
                    crate::texture::ahead::send(job);
                }
            }
            let late = late && ahead.is_none();
            // (From here on there is a list: no run ahead of the lists gets
            // this far.)
            if let Some(list) = list
                && let Some(view) = &view
                && ahead.is_none()
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                readable(list, sampled.kind, view);
                crate::texture::PICKING.set(None);
            }
            if shows_other
                && let Some(list) = list
                && let Some(handle) = heap.handle(index)
            {
                host.texture_slot_flip(list, index, handle);
            }
            if late
                && let Some(list) = list
                && let Some(handle) = heap.handle(index)
            {
                host.texture_slot_show_after(list, index, handle);
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(list) = list
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = crate::descriptor::host::device_removed()
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, "the host device went while textures picked by index were made ready; last: {text}");
                crate::host::log_removal_context();
                return;
            }
            let (bytes, whole) = crate::texture::staged(resource, there.is_none()).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some((_, _, mapped)) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(again));
                slots.ended(Outcome::Tabled);
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            let memory = if again.is_none() && heap_recheck() {
                crate::texture::staged_memory(resource)
            } else {
                None
            };
            crate::texture::unstage(resource);
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if room && since_asked >= 32 << 20 {
                since_asked = 0;
                room = crate::resource::room(crate::host::host().and_then(|h| h.video_memory()));
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            stage_time::STAGED.add(1);
            // Uploaded whole (or partly, `VICTORY_RECHECK_PARTLY`): looked at
            // again (see above).
            tells.tell(index, write, recheck(again, memory));
            slots.ended(if ahead.is_some() { Outcome::Ahead } else { Outcome::Staged });
        }
        slots.done();
        // Told before anything after the loop looks at the queue.
        tells.flush();
        // (Stopped for want of time if the bytes were not spent. The runs
        // ahead of the lists are counted on their own line, `heap_ahead`.)
        #[cfg(feature = "diagnostics")]
        if !ahead_mode {
            stage_time::ran(
                PASS_BUDGET.get().is_some(),
                began.elapsed(),
                short,
                (!served).then(|| SPENT.load(Ordering::Relaxed) < bytes_at_most),
                census[1],
                due.len() as u64,
                span,
                settled,
            );
        }
        if baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        if capped.is_some() {
            PASS_FRAME_NANOS.fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
            if !served {
                PASS_CAPPED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // It may write the arguments a window holds clamped.
        self.window = None;
        #[cfg(any(feature = "diagnostics", feature = "harness"))]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                crate::pipeline::note_drop(self.pipeline as This);
            }
            return;
        }
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_builder_off();
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "a dispatch without a host pipeline dropped"
            );
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, victory_shader::emit::USER_DISPATCH_THREADS_X) {
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
                // (Not what `bind` set there: the next bind sets it again.)
                self.set_roots[1].forget(param);
            }
        }
        // D3D12 runs at most 65,535 groups in each dimension; the console
        // more (list item X15, xcl pull request 1428 folds such dispatches).
        // Said once, with the program, so the fold is only made if a run
        // needs it; the host runs what it runs of it as before.
        if x > 65535 || y > 65535 || z > 65535 {
            once!(pipeline = p.name, x, y, z, "a dispatch of more than 65,535 groups in a dimension: the host runs no more than that");
        }
        // SAFETY: an open list with everything set.
        unsafe { list.list.Dispatch(x, y, z) };
        self.buffers_written();
        DISPATCHED.add(1);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && crate::ambient::on()
            // A hold of the reflections not after a dispatch of no groups:
            // the program wrote nothing, and the hold would rewrite what its
            // image held before (`crate::ambient::hold_follows`).
            && (!role.holds_image() || crate::ambient::hold_follows(role, Some([x, y, z]), false))
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
    }

    /// Which surfaces a dispatch of the reflections' miss program
    /// (`CS_RayMiss`) is of: its first root constant
    /// (`crate::ambient::MISS_OPAQUE`, `MISS_ALPHA`, then water's);
    /// `u32::MAX` if unknown.
    fn miss_layer(&self, p: &HostPipeline) -> u32 {
        p.stages
            .first()
            .map(|s| s.translated())
            .and_then(|t| t.used.iter().find(|u| u.root == RootType::Constants))
            .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(Root::Constants(c)) => c.first().copied(),
                _ => None,
            })
            .unwrap_or(u32::MAX)
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    ///
    /// For the miss program (`Role::Miss`) the rays' image and the depth are
    /// searched for in its tables and in the frame's, the stencil plane of a
    /// depth-stencil texture left out (trustno1-coder/VIctory-NVIDIA main
    /// 829188e9; the depth made readable first, a45bea7d). The image and the
    /// depth are only bound to views of their kind (3bf9ad49).
    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, ALPHA, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, RADIANCE, Role, Views};
        // The holds of the reflections: their image alone (`hold_views`).
        if role.holds_image() {
            return self.ambient_hold(list, p, role);
        }
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        // Which surfaces the miss program's rays are of (its first root
        // constant): water's reflections are left as they are (the depth
        // here is of what lies under it); the alpha layer's unless
        // `VICTORY_AMBIENT_SPECULAR_ALPHA=0`.
        if role == Role::Miss && !crate::ambient::reflections() {
            return false;
        }
        let layer = match role {
            Role::Miss => self.miss_layer(p),
            _ => 0,
        };
        if role == Role::Miss
            && !(layer == crate::ambient::MISS_OPAQUE
                || (crate::ambient::specular_alpha() && layer == crate::ambient::MISS_ALPHA))
        {
            crate::ambient::note_miss(MissNote::Water);
            return false;
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        // The title resources of the shader views found, by their handle: the
        // depth the pass reads is made readable before it runs (it may still
        // be in the depth-read state the title's draws left it in).
        let found_views: std::cell::RefCell<Vec<(u64, usize)>> = std::cell::RefCell::default();
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            // A view of a texture the title placed in its memory is a placed
            // record; its host texture is the one placed_texture names
            // (upstream's run final-3: the miss program's depth and most of
            // its textures).
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match (kind, view) {
                (ResourceType::Srv, View::Shader(r, _))
                | (ResourceType::Uav, View::Unordered(r, ..)) => r,
                _ => return None,
            };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            let handle = heap.gpu_handle((start + offset * 4) / 32);
            if kind == ResourceType::Srv {
                found_views.borrow_mut().push((handle.ptr, resource));
            }
            Some((desc, handle))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Alpha => ALPHA,
            Role::Miss => MISS_LIGHT,
            // (`ambient_hold`, above.)
            Role::Reflect | Role::History => return false,
        };
        // Variants of the miss program bind the rays' image and the depth at
        // other places of their tables than the one found first (upstream's
        // run final-1: 416 of 472 dispatches had "other tables"): where the
        // usual place has none, the first table entry of that kind that
        // fits (a 2D R11G11B10 image; a 2D 32-bit depth twice its size).
        // A depth-stencil texture's view of its stencil plane (formats
        // X32_TYPELESS_G8X24_UINT, X24_TYPELESS_G8_UINT, or a 2D view of plane
        // 1) is no depth: the estimate made of it puts every point far away
        // with its normal to the camera (flat floors). Seen in upstream's
        // capture haze2: after the _ReflectiveCaustics variant
        // 34fb51b8a0312e82 the place (0,464) named a stencil plane.
        // (The description's words are D3D12_SHADER_RESOURCE_VIEW_DESC's: its
        // union starts at word 4, so a 2D view's plane is word 6.)
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        // A 32-bit depth (with or without its stencil).
        let depth_32 = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            matches!(
                d.Format,
                DXGI_FORMAT_R32_TYPELESS
                    | DXGI_FORMAT_D32_FLOAT
                    | DXGI_FORMAT_R32G8X24_TYPELESS
                    | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = match role {
            Role::Miss => entry(ResourceType::Uav, at).or_else(|| {
                scan(ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            _ => entry(ResourceType::Uav, at),
        };
        let usual_depth = |at: (u8, u32)| {
            if stencil_at(at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(?role, ?at, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
                }
                None
            } else {
                entry(ResourceType::Srv, at)
            }
        };
        // Twice the rays' image each way: the picture's size.
        let twice = |d: &D3D12_RESOURCE_DESC, w: u64, h: u32| {
            d.Width.abs_diff(w * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
        };
        let depth = match role {
            Role::Resolve => usual_depth(DEPTH).or_else(|| {
                let size = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
            }),
            Role::Miss => usual_depth(MISS_DEPTH)
                .filter(|(d, _)| image.as_ref().is_some_and(|(i, _)| twice(d, i.Width, i.Height)))
                .or_else(|| {
                    // The picture's depth: twice the rays' image each way
                    // (upstream's run final-4: a looser match took another
                    // depth texture, which the size check then refused).
                    let half = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                    scan(ResourceType::Srv, &|d| {
                        depth_like(d) && depth_32(d) && half.is_some_and(|(w, h)| twice(d, w, h))
                    })
                })
                .or_else(|| {
                    // In the opening's cutscenes the miss program's own places
                    // hold no depth of the picture (its usual place a 1x1
                    // texture; upstream's run loops1: no stand-in for 80 s,
                    // reflections of the bright sky in dark rooms and on
                    // eyes). The picture's depth is still in the frame's
                    // table, at a place this program does not read (capture
                    // haze2: place 752 of table 0, the depth plane of the
                    // depth-stencil target; place 448 its stencil plane).
                    // So: every place of that table, the depth-stencil
                    // target's depth plane first, then any 32-bit depth of
                    // that size.
                    use windows::Win32::Graphics::Dxgi::Common::{
                        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                        DXGI_FORMAT_R32G8X24_TYPELESS,
                    };
                    let (w, h) = image.as_ref().map(|(d, _)| (d.Width, d.Height))?;
                    let Some(Root::Table(table)) = self.roots_ref(true).first() else {
                        return None;
                    };
                    let start = match self.ambient_tables.iter().find(|m| m.0 == 0) {
                        Some(m) => m.1,
                        None => self.user_value(true, 0, RootType::Table, 0),
                    };
                    let mut plain = None;
                    for offset in (0..1600u32).step_by(8) {
                        let Some(view) = crate::descriptor::view(table + u64::from(offset) * 4) else {
                            continue;
                        };
                        if stencil_view(Some(view.clone())) {
                            continue;
                        }
                        let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                        let View::Shader(resource, _) = view else {
                            continue;
                        };
                        let Some(host) = crate::resource::host_resource(resource as This) else {
                            continue;
                        };
                        // SAFETY: a live resource.
                        let d = unsafe { host.GetDesc() };
                        if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || !twice(&d, w, h) {
                            continue;
                        }
                        let found = (d, heap.gpu_handle((start + offset * 4) / 32));
                        match d.Format {
                            DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
                                found_views.borrow_mut().push((found.1.ptr, resource));
                                static WIDE: AtomicU64 = AtomicU64::new(0);
                                if WIDE.fetch_add(1, Ordering::Relaxed) == 0 {
                                    tracing::info!(offset, "reflections stand-in: the picture's depth taken from the frame's table, a place the miss program does not read (counted once)");
                                }
                                return Some(found);
                            }
                            DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT if plain.is_none() => {
                                found_views.borrow_mut().push((found.1.ptr, resource));
                                plain = Some(found);
                            }
                            _ => {}
                        }
                    }
                    plain
                }),
            Role::Radiance | Role::Air | Role::Alpha | Role::Reflect | Role::History => None,
        };
        // The rays' image alone, for a miss program whose tables hold no depth
        // of the picture (`crate::ambient::without_depth`,
        // `VICTORY_AMBIENT_SPECULAR_BOUND=1`).
        let without_depth = |of: &D3D12_RESOURCE_DESC, image: D3D12_GPU_DESCRIPTOR_HANDLE| {
            role == Role::Miss
                && of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && of.Format.0 == 26
                && crate::ambient::without_depth(list, &Views {
                    image,
                    depth: None,
                    size: [of.Width as u32, of.Height],
                    slices: 1,
                    depth_size: [of.Width as u32, of.Height],
                })
        };
        let Some((of, image)) = image else {
            once!(?role, "no stand-in for the indirect light: missing image UAV");
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        };
        let depth = match role {
            Role::Resolve | Role::Miss => match depth {
                Some(found) => Some(found),
                None => {
                    once!(?role, "no stand-in for the indirect light: missing depth SRV");
                    if role == Role::Miss {
                        // With the image and no depth: the light around,
                        // without a direction, if that is asked for.
                        let bound = without_depth(&of, image);
                        crate::ambient::note_miss(if bound { MissNote::Bound } else { MissNote::NotReady });
                        // Once per program: what its tables hold, so one
                        // run names the place of the rays' image and of the
                        // depth.
                        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.len() < 16 && !seen.contains(&p.name) {
                            seen.push(p.name.clone());
                            let held: Vec<String> = t
                                .used
                                .iter()
                                .filter(|u| {
                                    u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv)
                                })
                                .map(|u| {
                                    let at = (u.slot, u.table_offset_dwords);
                                    match entry(u.kind, at) {
                                        Some((d, _)) => format!(
                                            "{:?}{:?} {}x{} f{} dim{}{}",
                                            u.kind,
                                            at,
                                            d.Width,
                                            d.Height,
                                            d.Format.0,
                                            d.Dimension.0,
                                            if stencil_at(at) { " stencil" } else { "" }
                                        ),
                                        None => format!("{:?}{:?} -", u.kind, at),
                                    }
                                })
                                .collect();
                            tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
                        }
                        return bound;
                    }
                    return false;
                }
            },
            Role::Radiance | Role::Air | Role::Alpha | Role::Reflect | Role::History => None,
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT.)
        let format = if role == Role::Resolve { 42 } else { 26 };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        // The resolve's depth is of its image's size; the miss program's
        // image is of half the picture's size, its depth (32-bit) of the
        // whole.
        let sizes = match (role, &depth) {
            (Role::Miss, Some((seen, _))) => {
                use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT;
                (depth_32(seen) || seen.Format == DXGI_FORMAT_R32_FLOAT)
                    && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            (_, Some((seen, _))) => (seen.Width, seen.Height) == (of.Width, of.Height),
            (_, None) => true,
        };
        if of.Format.0 != format || !sizes || volume != matches!(role, Role::Air | Role::Alpha) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            // The image is the rays', the depth found is not the picture's.
            if without_depth(&of, image) {
                crate::ambient::note_miss(MissNote::Bound);
                return true;
            }
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }
        // The depth the pass reads (Resolve and Miss; Radiance, Air and
        // Alpha read none): a shader resource, and still depth-read for the title's
        // draws that test it (D3D12 debug layer message 538 otherwise). A
        // texture that is no depth target takes the shader states only
        // (upstream a45bea7d).
        if let Some((seen, handle)) = &depth {
            let depth_title = found_views.borrow().iter().find(|(h, _)| *h == handle.ptr).map(|&(_, r)| r);
            if let Some(resource) = depth_title {
                let state = if seen.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    SHADER_RESOURCE
                };
                crate::list::ensure_state_as(list, resource as This, state, crate::list::Use::Read);
            }
        }
        let depth_size = depth.as_ref().map_or([of.Width as u32, of.Height], |(seen, _)| [seen.Width as u32, seen.Height]);
        let ran = crate::ambient::after(list, role, &Views {
            image,
            depth: depth.map(|(_, handle)| handle),
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size,
        });
        if ran && role == Role::Miss {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        ran
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    /// For the frame listing, after a draw whose shader `VICTORY_LIST_SLOTS`
    /// names: the heap slots it will pick textures from by index, and what
    /// the title and the host hold there (one `~slot` line each), with the
    /// words they were read from (`~raw` lines, to decode offline what is
    /// not decoded here).
    ///
    /// Where the slots are, for the title's character shaders
    /// (`PS_DeferredPedTexturedNC`, from their native code): in the small
    /// buffers and constants of the draw's own table (every word of those
    /// that names a texture view gets a line); in the material record, at
    /// the byte offset the draw's constants (table 1, dword 56) hold at
    /// 0x1c, of the buffer at table 0, dword 160; and in the record at the
    /// byte offset the second root constant holds of the buffer at table 0,
    /// dword 688. A word that is a small number by chance and names a
    /// texture gets a line too.
    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                // A small buffer or constants: its words.
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                // A texture read through the table: the title slot it sits in.
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    /// Up to 512 bytes of title memory at `address` as hex words (a `~raw`
    /// line), and a `~slot` line for every word of them that names a
    /// texture view in `heap`.
    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    /// One `~slot` line: where the slot number was read (`from`, byte
    /// `at`), what the title's heap holds in slot `index` with the state
    /// of that texture ([`view_state`]), what the host slot was made from,
    /// and what the queue of textures picked by index knows of it.
    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    /// A mesh draw under `VICTORY_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
            && match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, "a mesh dispatch of more groups than the host takes: cut");
                    }
                    match self.launch_stage() {
                        // The pipeline's launch stage runs the groups
                        // (`crate::launch`): the count as a root constant.
                        Some(launch) => {
                            crate::launch::record(list, launch.roots, crate::launch::Launch::Direct(x.min(65_535)));
                        }
                        // SAFETY: an open list with everything set.
                        None => unsafe { l6.DispatchMesh(x.min(65_535), 1, 1) },
                    }
                    self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    DRAWN.add(1);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        const CULL: [(&str, &str); 9] = [
            ("55679a0547649d0b", "tree"),
            ("89d08e561897d4e5", "tree_imposter"),
            ("9209777e8face9dd", "grass"),
            ("17af15c4015cb4b6", "prop"),
            ("fdd56d97a806bcca", "prop_nocull"),
            ("42f717f1b4d18e94", "simple"),
            ("1c4b3c0547e3e6fa", "slod"),
            ("9146291b38ea9ce1", "meshlet_args"),
            ("42683eebec081520", "depth_pyramid_cpu_occlusion"),
        ];
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{}={n}", c.1))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, c) in CULL.iter().enumerate() {
                if p.stages.iter().any(|s| s.shader.hash.as_str() == c.0) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    /// Whether root parameter `param` of the graphics or compute bind point
    /// must be set to the view or table at `value`: not if the host list
    /// holds that already ([`bind_dirty`]).
    fn root_new(&mut self, compute: bool, param: u32, value: u64) -> bool {
        let c = usize::from(compute);
        if !bind_dirty() {
            // (Set while off: nothing known when it is on again.)
            if self.set_roots[c].root() != 0 {
                self.set_roots[c].reset(0);
            }
            return true;
        }
        let new = self.set_roots[c].view(self.host_roots[c], param, value);
        BOUND[usize::from(!new)].add(1);
        new
    }

    /// As [`State::root_new`], for root constants.
    fn root_words_new(&mut self, compute: bool, param: u32, values: &[u32]) -> bool {
        let c = usize::from(compute);
        if !bind_dirty() {
            if self.set_roots[c].root() != 0 {
                self.set_roots[c].reset(0);
            }
            return true;
        }
        let new = self.set_roots[c].words(self.host_roots[c], param, values);
        BOUND[usize::from(!new)].add(1);
        new
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    fn table_entry(&mut self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        // (Unordered access is never left out: each records the shader's writes.)
        if u.kind != ResourceType::Uav && direct_memo() {
            return self.table_entry_memo(list, u.kind, handle, host, index);
        }
        if let Some(view) = host.mirror(index, handle, true) {
            readable(list, u.kind, &view);
            // Up to date by this draw: not the texture pass's to make.
            if crate::descriptor::host::is_texture_view(&view) {
                host.texture_slot_tabled(index, true);
            } else {
                host.slot_tabled(index);
            }
        }
    }

    /// [`State::table_entry`] with a memo per list (`VICTORY_DIRECT_MEMO`; off
    /// by default): a direct entry whose record, the list's epoch
    /// ([`HostList::epoch`]), the frame, the tested depth target and whether
    /// the stage stores are all as when this list last brought it up to date
    /// is left as it is, as a table the list made is ([`FreshTable::ready`]):
    /// nothing in the list changed that bringing it up to date depends on.
    /// From crossducking/RAZDA4A-XEN pull request 10, patch 6/6 (6d62e1f5,
    /// RAZDA4A XEN): 95 % hits, list binding 171 -> 145 ms a frame across
    /// list threads on an RX 9070 XT / 9950X3D, no frame-rate change there
    /// (its submitting thread bound the frame). Here the recording threads
    /// set the frame more often.
    fn table_entry_memo(
        &mut self,
        list: &HostList,
        kind: ResourceType,
        handle: u64,
        host: &crate::descriptor::host::HostHeap,
        index: u32,
    ) {
        // SAFETY: a descriptor slot in title memory (its heap holds `handle`).
        let words = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let tested = TESTED_DEPTH.get();
        let now = DirectReady {
            epoch: list.epoch(),
            frame: crate::frame::current(),
            tested: tested.0,
            stores: STORES.get(),
            words,
            depth: false,
        };
        let key = (handle, kind);
        if let Some(known) = self.direct_ready.get(&key)
            && known.same(&now)
        {
            DIRECT[0].add(1);
            if known.depth {
                TESTED_DEPTH.set((tested.0, true));
            }
            return;
        }
        DIRECT[1].add(1);
        let Some(view) = host.mirror(index, handle, true) else {
            self.direct_ready.remove(&key);
            return;
        };
        TESTED_DEPTH.set((tested.0, false));
        readable(list, kind, &view);
        let depth = TESTED_DEPTH.get().1;
        TESTED_DEPTH.set((tested.0, tested.1 || depth));
        // Up to date by this draw: not the texture pass's to make.
        if crate::descriptor::host::is_texture_view(&view) {
            host.texture_slot_tabled(index, true);
        } else {
            host.slot_tabled(index);
        }
        if self.direct_ready.len() < MOST_DIRECT_READY || self.direct_ready.contains_key(&key) {
            // (The epoch as it is now: what this changed itself it need not
            // do again.)
            self.direct_ready.insert(key, DirectReady { epoch: list.epoch(), depth, ..now });
        }
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    ///
    /// `half`: the table descriptors the shader moves sixteen bits a
    /// channel as unsigned integers (`HostShader::half_views`). A table
    /// with a 16-bit float or signed buffer view at one of them is made
    /// afresh as well, with that view in the unsigned format of the same
    /// layout (`descriptor::host::half_view`): the title's own slot keeps
    /// the title's format for the shaders that read it as floats.
    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        used: &[UsedResource],
        indexed: &[RootIndexedView],
        half: &[(u8, u32)],
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        let tables = |u: &&UsedResource| u.root == RootType::Table;
        // With `VICTORY_CBV_IN_PLACE` a constant buffer view is a raw view of
        // its bytes, on 16 (`descriptor::host::cbv`), which the title's own
        // slot shows: such a table stays in place, its constants brought up
        // to date as a buffer view's are (`readable`). Not one whose views the
        // program picks by an index: only a fresh table makes the slots the
        // index selects.
        let in_place = crate::descriptor::host::cbv::on();
        let mut fresh: Few<u8, 16> = Few::default();
        for u in used.iter().filter(tables).filter(|u| u.kind == ResourceType::Cbv) {
            if !fresh.contains(&u.slot) && (!in_place || indexed.iter().any(|index| index.table_slot == u.slot)) {
                fresh.push(u.slot);
            }
        }
        // (The tables made afresh for a constant buffer view: the first of
        // `fresh`.)
        #[cfg(feature = "diagnostics")]
        let for_constants = fresh.len();
        // The view shown in place of the title's at dword `at` of the table
        // in root parameter `slot`, if the shader moves halves there and
        // the title's view is a 16-bit float or signed buffer view.
        let halved = |state: &Self, slot: u8, at: u32| -> Option<View> {
            if !half.contains(&(slot, at)) {
                return None;
            }
            let Some(&Root::Table(table)) = state.roots_ref(compute).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::host::half_view(&crate::descriptor::view(table + u64::from(at) * 4)?)
        };
        for &(slot, at) in half {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let Some(view) = crate::descriptor::view(table + u64::from(at) * 4) else {
                continue;
            };
            if crate::descriptor::host::half_view(&view).is_some() {
                if !fresh.contains(&slot) {
                    fresh.push(slot);
                }
            } else if let Some(format) = crate::descriptor::host::half_inexact(&view) {
                once!(
                    format,
                    "a shader moves a buffer's 16-bit channels as integers through a view whose values the console converts: they are read and written unconverted"
                );
            }
        }
        // Tables reaching past a host heap smaller than the title's (the
        // host's limit, 1,000,000 views on NVIDIA) are made afresh too: the
        // title's slots there have no host slot of their own. (With
        // `VICTORY_FAR_TABLES` such a table is noted in `past` too, made afresh
        // for other reasons as well or not: kept across lists if only for
        // this.)
        let far = crate::descriptor::host::far::on();
        let mut past: Few<u8, 16> = Few::default();
        for u in used.iter().filter(tables) {
            if fresh.contains(&u.slot) && (!far || past.contains(&u.slot)) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            let end = table + u64::from(u.table_offset_dwords) * 4;
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
                continue;
            };
            if index >= host.count() {
                if far {
                    past.push(u.slot);
                }
                if !fresh.contains(&u.slot) {
                    fresh.push(u.slot);
                    #[cfg(feature = "diagnostics")]
                    PAST_AT[(index >> 17).min(PAST_AT.len() as u32 - 1) as usize].add(1);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            // (Counted again here by why.)
            let mut seen: Few<u8, 16> = Few::default();
            for u in used.iter().filter(tables) {
                if !seen.contains(&u.slot) {
                    seen.push(u.slot);
                }
            }
            let cbv_slots: Few<u8, 16> = {
                let mut f: Few<u8, 16> = Few::default();
                for u in used.iter().filter(tables).filter(|u| u.kind == ResourceType::Cbv) {
                    if !f.contains(&u.slot) {
                        f.push(u.slot);
                    }
                }
                f
            };
            // (Every one of them without `VICTORY_CBV_IN_PLACE`.)
            let for_constants = &fresh[..for_constants];
            let halves = half.iter().filter(|(slot, _)| fresh.contains(slot) && !for_constants.contains(slot)).map(|&(slot, _)| slot).fold(Few::<u8, 16>::default(), |mut f, slot| {
                if !f.contains(&slot) {
                    f.push(slot);
                }
                f
            });
            let cbv = for_constants.len() as u64;
            let past = (fresh.len() as u64).saturating_sub(cbv + halves.len() as u64);
            // Tables with a constant buffer view that stay in place.
            let kept = if in_place { cbv_slots.iter().filter(|slot| !fresh.contains(slot)).count() as u64 } else { 0 };
            FRESH_WHY[0].add(cbv);
            FRESH_WHY[1].add(halves.len() as u64);
            FRESH_WHY[2].add(past);
            FRESH_WHY[3].add(seen.len() as u64);
            FRESH_WHY[4].add(kept);
        }
        fresh.sort_unstable();
        for u in used.iter().filter(tables) {
            if !fresh.contains(&u.slot) {
                self.table_entry(list, u, compute);
            }
        }
        let mut made = Few::default();
        // The slots selected of each table below (`bind_scratch`: the list
        // state's room, else a new vector for each as before).
        let kept = bind_scratch();
        let mut selected: Vec<u32> = if kept { std::mem::take(&mut self.scratch.selected) } else { Vec::new() };
        for &slot in fresh.iter() {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // (Their places among `used`.)
            let mut places: Few<u16, 32> = Few::default();
            for (i, _) in used.iter().enumerate().filter(|(_, u)| tables(u) && u.slot == slot) {
                places.push(i as u16);
            }
            let entries = || places.iter().map(|&i| &used[usize::from(i)]);
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                continue;
            }
            let Some(host) = heap.host() else {
                continue;
            };
            if kept {
                selected.clear();
            } else {
                selected = Vec::new();
            }
            selected.extend(indexed.iter().filter(|index| index.table_slot == slot).map(|index| {
                let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                // The shader adds i32 byte offsets and shifts by 5.
                index.byte_offset.wrapping_add(constant << index.shift) / 32
            }));
            // The descriptors the shader moves halves through are made too,
            // and the table reaches them: they may lie past the range starts
            // the entries give (a range of several views names only its
            // first; review on #927).
            selected.extend(
                half.iter()
                    .filter(|&&(s, _)| s == slot)
                    .map(|&(_, at)| at / 8),
            );
            selected.sort_unstable();
            selected.dedup();
            if kept && !selected.is_empty() {
                BOUND[2].add(1);
            }
            let n = entries()
                .map(|u| u.table_offset_dwords / 8)
                .chain(selected.last().copied())
                .max()
                .unwrap_or(0)
                + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, "fresh descriptor table exceeds the available span");
                continue;
            }
            // The table and what its entries hold (record words).
            let key = {
                let mut h = RecordHash::default();
                for k in 0..n {
                    let at = table + u64::from(k) * 32;
                    // SAFETY: a descriptor slot in title memory.
                    h.add(unsafe { (at as *const [u32; 3]).read_unaligned() });
                    // (Another table than the same slots made for a shader
                    // that reads them in the title's formats.)
                    if half.contains(&(slot, k * 8)) {
                        h.add([u32::MAX, slot.into(), k]);
                    }
                }
                (table, n, h.0)
            };
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = (used.as_ptr() as usize, used.len(), STORES.get(), TESTED_DEPTH.get().0);
            // (`VICTORY_FAR_TABLES`: a table made afresh only for reaching past
            // the host heap's end, not made in this list yet, is bound from a
            // copy kept of the same records (or of the same but its constant
            // buffer views, made again), or made into slots kept for such
            // tables, `crate::descriptor::host::far`; brought up to date below
            // as a table made in the list is. Not one made afresh for a 16-bit
            // view shown converted, or for constants of its own: as before.)
            if far && past.contains(&slot) && !self.fresh_tables.contains_key(&key) {
                use crate::descriptor::host::far::{Why, bind, excluded};
                let halves = half.iter().any(|&(s, _)| s == slot);
                let constants = used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.kind == ResourceType::Cbv)
                    && (!in_place || indexed.iter().any(|index| index.table_slot == slot));
                if halves || constants {
                    excluded(if halves { Why::Halves } else { Why::Constants });
                } else if let Some(first) = bind(host, std::ptr::from_ref(heap) as usize, table, n, &mut self.far_held) {
                    self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Few::default(), far: true });
                }
            }
            if let Some(known) = self.fresh_tables.get_mut(&key) {
                let first = known.first;
                // (A far table kept: its constant buffer views are brought up
                // to date here too, every one of them, as a table made afresh
                // copied every one.)
                let far_copy = known.far;
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && entries().all(|u| u.kind != ResourceType::Uav);
                if once
                    && known.epoch == list.epoch()
                    && let Some((_, depth)) = known.ready.iter().find(|(r, _)| *r == reader)
                {
                    if *depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                for u in entries().filter(|u| far_copy || u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = crate::descriptor::view(handle) {
                        readable(list, u.kind, &view);
                    }
                }
                for &k in &selected {
                    if entries().any(|u| u.table_offset_dwords / 8 == k) {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle) {
                        if let Some(kind) = view_kind(&view) {
                            readable(list, kind, &view);
                        } else if far_copy && matches!(view, View::Constant(..)) {
                            readable(list, ResourceType::Cbv, &view);
                        }
                    }
                }
                if far_copy {
                    // The constant buffer views no entry names and no index
                    // picks (a program may index past its entries).
                    for k in 0..n {
                        if entries().any(|u| u.table_offset_dwords / 8 == k) || selected.binary_search(&k).is_ok() {
                            continue;
                        }
                        let handle = table + u64::from(k) * 32;
                        if crate::descriptor::record_at(handle).is_some_and(crate::descriptor::names_constant)
                            && let Some(view) = crate::descriptor::view(handle)
                        {
                            readable(list, ResourceType::Cbv, &view);
                        }
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_tables.get_mut(&key) {
                    // (The epoch as it is now: what this changed itself it
                    // need not do again.)
                    let epoch = list.epoch();
                    if known.epoch != epoch {
                        known.epoch = epoch;
                        known.ready.clear();
                    }
                    if known.ready.len() < 16 {
                        known.ready.push((reader, depth));
                    }
                }
                made.push((slot, first * 32));
                continue;
            }
            // (Noted in `dynamic`, to go back with the list's others.)
            let Some(first) = take_slots(&mut self.dynamic, &mut self.block, std::ptr::from_ref(heap) as usize, host, n) else {
                // No room: the draw must not run with the title's own
                // offsets (slots never made for it); `bind` drops it.
                made.push((slot, u32::MAX));
                continue;
            };
            self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Few::default(), far: false });
            crate::slow_calls::fresh_table();
            // The title's own slots of this table: what the draw reads of
            // them it brings up to date here, in the dynamic slots.
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names.)
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || entries().any(|u| u.table_offset_dwords / 8 == k)) {
                    host.slot_tabled(title + k);
                }
            }
            let list_views = crate::descriptor::host::list_views();
            // (`VICTORY_LISTED_READ_ONCE`: the view a slot reads handed back
            // by `make_listed`, not looked up again.)
            let read_once = crate::descriptor::host::read_once::on();
            // (`VICTORY_KEEP_BY_LIST` holds as `VICTORY_LIST_HOLDS` does.)
            let hold = (crate::descriptor::host::list_holds() || crate::descriptor::host::keep_by_list()).then_some(list);
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            // (`VICTORY_TABLE_COPY_ONE`: the copies `make_listed` makes for
            // the table, written in one call when it is done.)
            let copies = crate::descriptor::host::copies::Table::begin();
            // The whole range: a shader may index past the entries its
            // used-resource list names (descriptor arrays).
            for k in 0..n {
                let index = first + k;
                // A shader that moves half bits needs the unsigned view,
                // not the title's FLOAT/SINT view cached by make_listed.
                // Decide this before the fast path, which otherwise skips
                // the reinterpretation below entirely.
                let shown = halved(self, slot, k * 8);
                // (`read_once`: what the slot's entry reads it as, known
                // before `make_listed` decides with it below.)
                let entry = (read_once && list_views && shown.is_none())
                    .then(|| entries().find(|u| u.table_offset_dwords / 8 == k).map(|u| u.kind));
                // Whether the slot's view is read below (no entry known: not
                // asked, and looked up as before if it is).
                let reads = |known: &crate::descriptor::host::Listed| {
                    let Some(entry) = entry else {
                        return false;
                    };
                    let kind = entry.or_else(|| selected.binary_search(&k).ok().and(known.kind));
                    // (Not a shader resource view up to date at the list's
                    // epoch with the same depth target tested.)
                    kind.is_some_and(|kind| {
                        kind != ResourceType::Srv
                            || known.ready.0 != list.epoch()
                            || known.ready.1 != TESTED_DEPTH.get().0
                    })
                };
                // A view this list has made before: its descriptor copied,
                // and nothing more if nothing changed in the list since.
                if list_views
                    && shown.is_none()
                    && let Some(words) = crate::descriptor::record_at(table + u64::from(k) * 32)
                    && let Some((mut listed, place, read)) = host.make_listed(recording, words, index, hold, reads)
                {
                    let kind = entry
                        .unwrap_or_else(|| entries().find(|u| u.table_offset_dwords / 8 == k).map(|u| u.kind))
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = TESTED_DEPTH.get();
                        if kind == ResourceType::Srv && listed.ready.0 == list.epoch() && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some(view) =
                            read.or_else(|| crate::descriptor::host::listed_view(recording, words, place))
                        {
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                        }
                    }
                    if let Some(title) = title_first
                        && listed.texture
                        && listed.tabled != Some((title + k, kind.is_some()))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, place, listed);
                    }
                    continue;
                }
                let used = entries().find(|u| u.table_offset_dwords / 8 == k);
                match crate::descriptor::view(table + u64::from(k) * 32) {
                    Some(View::Constant(address, size)) => {
                        #[cfg(feature = "diagnostics")]
                        CBV_ALIGN[if address % 256 == 0 { 0 } else if address % 16 == 0 { 1 } else { 2 }].add(1);
                        // (Behind a copy at its place that wrote them: as the
                        // card has them here, `VICTORY_PLACED_SNAPSHOT`.)
                        if let Some((buffer, gpu)) = list.place_constant(address as usize, size as usize) {
                            host.constant_at(index, &buffer, gpu, size);
                            continue;
                        }
                        // (Shown on the host copy of their title memory, with no
                        // fill to wait for, `VICTORY_DIRECT_CONSTANTS`.)
                        if let Some((buffer, gpu)) = list.direct_constant(address as usize, size, (std::ptr::from_ref(heap) as usize, index)) {
                            host.constant_at(index, &buffer, gpu, size);
                            continue;
                        }
                        // (A copy of their own, or one the views of the same
                        // bytes share, `VICTORY_CBV_ONCE`.)
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        let Some((buffer, gpu)) = list.constants_held(address as *const u8, size, slot) else {
                            // (Read as raw bytes with `VICTORY_CBV_IN_PLACE`:
                            // a null raw view.)
                            if in_place {
                                host.null_raw_at(index);
                            } else {
                                host.make_null(index);
                            }
                            continue;
                        };
                        host.constant_at(index, &buffer, gpu, size);
                    }
                    Some(view) => {
                        host.make_at(index, shown.as_ref().unwrap_or(&view));
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        if let Some(kind) = kind {
                            readable(list, kind, &view);
                        }
                        // The title's slot is a table's: out of the queue
                        // of textures picked by index if the draw read it
                        // (its texture is up to date now), and made in
                        // place as the texture pass would have made it,
                        // for a shader that picks it by index all the same.
                        if let Some(title) = title_first
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some());
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                    }
                    None => {
                        host.make_null(index);
                        if used.is_some() {
                            once!(slot, "a table entry without a view");
                        }
                    }
                }
            }
            drop(copies);
            made.push((slot, first * 32));
        }
        if kept {
            self.scratch.selected = selected;
        }
        made
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.add(1);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from, n * 3 * stride, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; n * 3 * stride];
                let held = (!crate::host::read_into(from as *const u8, &mut read)).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles not drawn");
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.add(1);
        }
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    fn buffers_written(&mut self) {
        if batches() == 2 {
            if let Some(batch) = &mut self.batch {
                batch.wrote = true;
            }
        } else {
            self.end_batch(crate::indirect::lean::Ended::Dispatched);
        }
        if batches() == 2 {
            self.launch_wrote = true;
        } else {
            self.launch_ordered = false;
        }
    }

    /// A draw with the pipeline `p` was recorded (as [`State::buffers_written`]
    /// if its shaders can store to buffers).
    fn drew(&mut self, p: Option<&HostPipeline>) {
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.end_batch(crate::indirect::lean::Ended::Stored);
            self.launch_ordered = false;
        }
    }

    /// The open batch, if any, ends for `why` (counted on the frame line,
    /// `crate::indirect::lean`).
    fn end_batch(&mut self, why: crate::indirect::lean::Ended) {
        if self.batch.take().is_some() {
            crate::indirect::lean::ended(why);
        }
    }

    /// A buffer was copied to: what was clamped of it ahead is clamped anew.
    pub(crate) fn copied(&mut self) {
        self.window = None;
        self.end_batch(crate::indirect::lean::Ended::Copied);
        self.launch_ordered = false;
    }

    /// The title waits for earlier work (a barrier or a pipeline sync).
    pub(crate) fn synced(&mut self) {
        if self.batch.as_ref().is_some_and(|b| b.wrote) {
            self.end_batch(crate::indirect::lean::Ended::Waited);
        }
        if std::mem::take(&mut self.launch_wrote) {
            self.launch_ordered = false;
        }
    }

    /// The launch stage of the pipeline the next draw binds
    /// (`crate::launch`), if it has one.
    fn launch_stage(&self) -> Option<&'static crate::pipeline::host::Launch> {
        // (That of the masked twin where the draw took it: its root
        // parameters can be others.)
        let masked = if self.masked_bound {
            crate::pipeline::host_pipeline_masked(self.pipeline as This, &self.target_formats)
        } else {
            None
        };
        match masked {
            Some(p) => p.launch.as_ref(),
            None => crate::pipeline::host_pipeline_for(self.pipeline as This, &self.target_formats)?.launch.as_ref(),
        }
    }

    /// Before a launched record: our wait for every earlier shader write,
    /// where a batch of clamps would have been opened anew (something that
    /// may write arguments since the last one, or a host list of its own).
    fn launch_order(&mut self, list: &HostList) {
        const LAUNCH_USE: usize = usize::MAX - 0x79;
        let fresh = list.first_use(LAUNCH_USE);
        if fresh || !self.launch_ordered {
            crate::launch::wait(list);
            self.launch_ordered = true;
        }
    }

    /// Indirect mesh records without a count buffer launched by the
    /// pipeline's stage (`crate::launch`): `max` records `stride` bytes
    /// apart at `offset` of the copy `args`, each read by its draw where
    /// the title wrote it. `None` if they go the clamp's way instead (no
    /// stage, more records than are launched one by one, or not 4-byte
    /// aligned).
    #[allow(clippy::too_many_arguments)]
    fn launched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        offset: u64,
        (stride, max, len): (u32, u32, u64),
        p: &HostPipeline,
    ) -> Option<bool> {
        /// The most records of one call launched one by one.
        const MOST: u32 = 64;
        // (Whether there is a stage; the one the draw takes is asked below.)
        self.launch_stage()?;
        if max > MOST || !offset.is_multiple_of(4) || !stride.is_multiple_of(4) {
            return None;
        }
        self.window = None;
        // As for the clamp: the title's CPU side of the records, at the
        // submission; the list holds the copy from here on.
        args.refresh(list, arguments, len);
        if !self.prepare_for(list, false, true) {
            return Some(false);
        }
        // The stage of the pipeline the draw took (the masked twin's under a
        // sample mask, part 3's P9).
        let Some(launch) = self.launch_stage() else {
            return Some(false);
        };
        self.launch_order(list);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("indirect kind 10 max {max} at {arguments:#x} launched"), false));
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, 10, max, &self.user);
        // SAFETY: a live buffer.
        let base = unsafe { args.buffer.GetGPUVirtualAddress() } + offset;
        self.mesh_scissor(list, true);
        let mut ran = true;
        for i in 0..max {
            let at = base + u64::from(i) * u64::from(stride);
            ran &= crate::launch::record(list, launch.roots, crate::launch::Launch::Record(at));
        }
        // (The stage's own parameters, which `bind` does not set: forgotten
        // all the same.)
        launch.roots.iter().for_each(|&r| self.set_roots[0].forget(r));
        self.mesh_scissor(list, false);
        self.drew(Some(p));
        if ran {
            DRAWN.add(1);
        }
        Some(ran)
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]). `None` if it
    /// cannot be clamped in one.
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
    ) -> Option<(ID3D12Resource, u64)> {
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.end_batch(crate::indirect::lean::Ended::List);
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.synced();
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        let refused = match &mut self.batch {
            Some(b) => match b.table.place(id, offset, kind) {
                Some(at) => return Some((b.scratch.clone(), at)),
                None => Some(b.table.refused(id)),
            },
            None => None,
        };
        if let Some(why) = refused {
            self.end_batch(why);
        }
        let (mut table, scratch) = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args))?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let at = table.place(id, offset, kind)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false });
        Some((scratch, at))
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        use crate::indirect::lean::{self, Route};
        // (`VICTORY_INDIRECT_TIMES`: this call's CPU time, in three parts.)
        let mut times = lean::Times::start();
        lean::called(kind, max == 1 && count.is_none());
        // (`VICTORY_INDIRECT_LEAN`: asked once a call.)
        let lean_on = lean::on();
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(any(feature = "diagnostics", feature = "harness"))]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("indirect rectangles without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (VICTORY_MESH_TEST=skip)");
            return false;
        }
        // Mesh records without a count buffer, of a pipeline with the launch
        // stage: each draw reads its record itself (`crate::launch`), no
        // clamp of ours before it.
        if kind == MESH
            && count.is_none()
            && crate::launch::on()
            && let Some(ran) = self.launched(list, &args, arguments, args.offset(arguments), (stride, max, len), p)
        {
            if ran {
                lean::ran(Route::Launched, false);
            } else {
                why("prepare failed, or no budget for the launch");
            }
            return ran;
        }
        // One record without a count: clamped in a batch (`batches`).
        let batch = if batches() > 0 && max == 1 && count.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, &args, arguments, kind)
        } else {
            None
        };
        if batch.is_some() {
            self.window = None;
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        // (`VICTORY_INDIRECT_LEAN`: a batched execution leaves the window's
        // mark alone, and does not ask whether its shaders store: the window
        // is dropped already, and neither decides anything else here. Why
        // the mark is not missed: `crate::indirect::lean::on`.)
        let past_window = lean_on && batch.is_some();
        if past_window && windows() {
            lean::left_out(false);
        }
        let windowed = !past_window
            && windows()
            && kind != DISPATCH
            && max == 1
            && count.is_none()
            && !p.stages.iter().any(|stage| stage.translated().stores);
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base) % u64::from(w.step) == 0 && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base));
        let route = match (&batch, &hit) {
            (Some(_), _) => Route::Batched,
            (None, Some(_)) => Route::Window,
            (None, None) => Route::Clamped,
        };
        let (bounded, at) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = &counter {
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0.
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records))
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records))
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0)
            }
        };
        // (Whether the host list had the pipeline the execution binds: one
        // that could have joined the one before it, as far as the pipeline
        // goes. Counted with diagnostics.)
        #[cfg(feature = "diagnostics")]
        let kept = match kind {
            DISPATCH => Some(p),
            _ => self.graphics_pipeline().map(|(g, _)| g),
        }
        .is_some_and(|g| self.host_pipeline == g.pso.as_raw() as usize);
        #[cfg(not(feature = "diagnostics"))]
        let kept = false;
        times.mark(0);
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => self.bind(list, p, true),
            _ => false,
        };
        times.mark(1);
        if !ran {
            why("prepare failed");
            return false;
        }
        // (`VICTORY_INDIRECT_LEAN`: the stage looked for only where
        // pipelines have one, `crate::indirect::lean::on`.)
        let stage_asked = !lean_on || crate::launch::on();
        if kind == MESH && !stage_asked {
            lean::left_out(true);
        }
        // A mesh call the launch stage does not take (a count buffer, more
        // records than are launched one by one): the same pipeline without
        // the stage (`crate::launch`).
        if kind == MESH
            && stage_asked
            && let Some(launch) = self.launch_stage()
        {
            let Some(plain) = launch.plain() else {
                why("no host pipeline without the launch stage");
                return false;
            };
            // SAFETY: an open list and a live pipeline of the same root
            // signature; the list keeps it.
            unsafe { list.list.SetPipelineState(plain) };
            list.keep(plain);
            self.host_pipeline = plain.as_raw() as usize;
            crate::launch::plain();
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == MESH {
            self.mesh_scissor(list, true);
        }
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        unsafe {
            list.list.ExecuteIndirect(
                signature,
                max,
                &bounded,
                at,
                counter.as_ref().map(|(s, _)| &s.buffer),
                counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
            )
        };
        if kind == MESH {
            self.mesh_scissor(list, false);
        }
        if kind == DISPATCH {
            self.buffers_written();
        } else {
            self.drew(Some(p));
        }
        // The stand-in for reflections after the program that gives rays
        // that found nothing the sky (`crate::ambient`, `Role::Miss`; the
        // title dispatches it indirectly; trustno1-coder/VIctory-NVIDIA
        // 2db59d48), the bound of the transparent surfaces' light
        // (`Role::Alpha`: KyleS98/VIctory-Neo a6e85c6 follows its indirect
        // dispatches too; direct ones are followed in `dispatch`), and the
        // holds of the reflections (`Role::Reflect`: the title dispatches
        // the resolves indirectly; not after a count buffer, whose count
        // the card reads and may be 0: `crate::ambient::hold_follows`) and
        // of their history (`Role::History`: the title dispatches
        // `CS_UpdateHistory` indirectly, and hooked on direct dispatches
        // alone another fork's guard never ran, another fork).
        if kind == DISPATCH
            && let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && match role {
                crate::ambient::Role::Miss => crate::ambient::reflections(),
                crate::ambient::Role::Alpha => true,
                // (An execution of no records ran nothing: as a dispatch of
                // no groups.)
                crate::ambient::Role::Reflect | crate::ambient::Role::History => {
                    crate::ambient::hold_follows(role, (max == 0).then_some([0; 3]), counter.is_some())
                }
                crate::ambient::Role::Resolve | crate::ambient::Role::Radiance | crate::ambient::Role::Air => false,
            }
            && crate::ambient::on()
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.add(1);
        } else {
            DRAWN.add(1);
        }
        lean::ran(route, kept);
        times.done();
        true
    }
}

/// `DispatchX`: the counts are threads (the console's dispatch initiator bit
/// "use thread dimensions"; DexNom/VIctory bc3cd4b0). Taken for groups, a
/// rehydration stage of the structure builder ran up to 64 times its threads
/// and stored over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `VICTORY_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once and kept for the process. Each thread keeps the ones it used: every
/// indirect execution (some 4,800 a frame from the recording threads) took
/// the table's mutex and a reference of the signature (list review RC-4).
fn host_signature(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    type Made = Vec<((u32, u32), &'static ID3D12CommandSignature)>;
    thread_local! {
        static SEEN: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Vec::new()) };
    }
    if let Some(s) = SEEN.with_borrow(|seen| seen.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| *s)) {
        return Some(s);
    }
    let found = host_signature_made(kind, stride)?;
    SEEN.with_borrow_mut(|seen| seen.push(((kind, stride), found)));
    Some(found)
}

fn host_signature_made(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), &'static ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(*s);
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature refused");
        return None;
    }
    // Kept for the process (a handful of kinds and strides).
    let signature: &'static ID3D12CommandSignature = Box::leak(Box::new(signature?));
    made.push(((kind, stride), signature));
    Some(signature)
}

/// Gets what a shader reads or writes through a view ready: buffer data
/// copied, textures moved to the state they need.
pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
}

/// LOCAL (fxceless a35c557393): the format of a host view of `texture`
/// whose description names `described`: that one, else the texture's own
/// (what the host gives a view without a format); 0 if neither is known.
fn bound_format(texture: Option<&ID3D12Resource>, described: Option<DXGI_FORMAT>) -> u32 {
    match (described, texture) {
        (Some(format), _) if format.0 != 0 => format.0 as u32,
        // SAFETY: a live texture.
        (_, Some(texture)) => unsafe { texture.GetDesc() }.Format.0 as u32,
        _ => 0,
    }
}

/// The host state a depth view needs of its texture: the read state if the
/// view writes no plane the format has (the title's read-only flags), else
/// the write state.
/// shortcut: whole textures have one state, so a view that writes one of
/// two planes counts as writing.
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// A few things, up to `N` of them without memory of the heap: what a draw's
/// tables are gone through with, some six lists a stage.
pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    /// All of them, if they are more.
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    /// Empties it; the room it took for more than `N` stays for the next.
    fn clear(&mut self) {
        self.len = 0;
        self.many.clear();
    }

    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
struct FreshTable {
    first: u32,
    /// The list's epoch ([`HostList::epoch`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target. (In place up to two: as a vector, a table read
    /// again took memory for its first reader.)
    epoch: u64,
    ready: Few<((usize, usize, bool, usize), bool), 2>,
    /// A far table kept across lists (`VICTORY_FAR_TABLES`), not made in
    /// this list: its constant buffer views show their host copies, brought
    /// up to date by every draw that binds it, as a table kept in place has
    /// them (`VICTORY_CBV_IN_PLACE`), not copies of the list's own.
    far: bool,
}

/// Whether direct table entries are left as they are when nothing they
/// depend on changed in the list (`VICTORY_DIRECT_MEMO`, on by default, `=0`
/// off; in-run A/B by its name; [`State::table_entry_memo`]). From
/// crossducking/RAZDA4A-XEN PR #10 (6d62e1f5): list binding 171 -> 145 ms a
/// frame there. Here (RTX 5070, Series S 1080p, three 900 s in-run A/Bs, all
/// phases): -1.11 +- 1.02, -1.76 +- 1.10 and -2.45 +- 0.95 ms of frame, CPU
/// -22 and -27 ms a frame; about 52,900 of 55,900 direct entries a frame left
/// as the list had them.
fn direct_memo() -> bool {
    crate::toggled!("VICTORY_DIRECT_MEMO")
}

/// The most direct entries a list remembers ([`State::direct_ready`]).
const MOST_DIRECT_READY: usize = 8192;

/// Direct table entries left as they were ([`State::table_entry_memo`]),
/// and those brought up to date with the memo on, since the last frame line.
static DIRECT: [crate::striped::Striped; 2] = [const { crate::striped::Striped::new() }; 2];

/// Tables made afresh since the last frame line, by why ([`State::tables`]):
/// a constant buffer view in them, a 16-bit view shown converted, reaching
/// past the host heap's end; the tables bound in all; and those with a
/// constant buffer view kept in place (`VICTORY_CBV_IN_PLACE`).
#[cfg(feature = "diagnostics")]
static FRESH_WHY: [crate::striped::Striped; 5] = [const { crate::striped::Striped::new() }; 5];

/// Tables made afresh for reaching past the host heap's end since the last
/// frame line, by the title slot their used view lies at, in steps of 2^17
/// (the last step: all past it): how far fewer dynamic slots would keep them
/// in place, and how many lie past the host's 1,000,000 views.
#[cfg(feature = "diagnostics")]
static PAST_AT: [crate::striped::Striped; 12] = [const { crate::striped::Striped::new() }; 12];

/// Draws and dispatches dropped since the last frame line because a table
/// found no free dynamic slots (their warning is said once).
#[cfg(feature = "diagnostics")]
static NO_SLOTS: crate::striped::Striped = crate::striped::Striped::new();

/// Constant buffer views in tables made afresh since the last frame line, by
/// their title address: 256-byte aligned (the host's rule), 16 only, other.
#[cfg(feature = "diagnostics")]
static CBV_ALIGN: [crate::striped::Striped; 3] = [const { crate::striped::Striped::new() }; 3];

/// A direct table entry as a list last brought it up to date
/// ([`State::table_entry_memo`]): the list's epoch after, the frame, the
/// tested depth target, whether the stage stores, the record; and whether
/// the entry was of the tested depth target.
#[derive(Clone, Copy)]
struct DirectReady {
    epoch: u64,
    frame: u64,
    tested: usize,
    stores: bool,
    words: [u32; 3],
    depth: bool,
}

impl DirectReady {
    /// Whether nothing the entry's bringing up to date depends on changed
    /// from `self` to `now`.
    fn same(&self, now: &DirectReady) -> bool {
        (self.epoch, self.frame, self.tested, self.stores, self.words)
            == (now.epoch, now.frame, now.tested, now.stores, now.words)
    }
}

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`VICTORY_READY_ONCE=0`: every entry is gone
/// through again at every draw).
fn ready_once() -> bool {
    crate::toggled!("VICTORY_READY_ONCE")
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

fn readable(list: &HostList, kind: ResourceType, view: &View) {
    const UNORDERED_ACCESS: u32 = 0x8;
    let _readable = crate::slow_calls::part(crate::slow_calls::Part::Readable);
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    // A constant buffer view of a table kept in place (`VICTORY_CBV_IN_PLACE`):
    // a raw view of its bytes on their host copy, brought up to date at
    // submission as a buffer view's are (no fill of its own).
    if let View::Constant(address, size) = *view {
        if kind == ResourceType::Cbv
            && let Some((shadow, address, len)) = crate::descriptor::host::cbv::copy(address, size)
        {
            shadow.refresh(list, address, len);
        }
        return;
    }
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() || !write_skip() {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(address, len, DECLARING.get());
                shadow.shader_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source.get()));
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                let _upload = crate::slow_calls::part(crate::slow_calls::Part::Upload);
                crate::texture::upload_from(list, *resource as This, first);
            }
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(*resource as This, false, false);
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            crate::list::ensure_state_as(list, *resource as This, state, crate::list::Use::Read);
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            // Unordered access to a depth texture is its colour twin's.
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state_as(list, *resource as This, UNORDERED_ACCESS, crate::list::Use::Write);
            }
        }
        _ => {}
    }
}

/// The pixel shaders whose draws get their slots listed
/// ([`State::slots_text`]): `VICTORY_LIST_SLOTS`, hash prefixes separated
/// by commas. None by default.
#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("VICTORY_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// A fingerprint of the 4 KiB of title memory at `at` (FNV-1a, 64 bits; of
/// 4 KiB of zeros it is always the same value, which `slots.py` knows), or
/// "unreadable".
#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The `bytes` of title memory at `at`: how many are mapped, and the
/// fingerprints of the first and the last 4 KiB (a texture's smallest
/// levels lie first, its largest last).
#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

/// Title texture `this` for the frame listing: its size, whether it has a
/// host copy (not made here), its staging buffer's state, whether the host
/// copied into it, and its memory ([`memory_state`]).
#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    // SAFETY: 56 bytes in the description's layout.
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

/// A view of the title's heap for the frame listing: a texture with its
/// state ([`texture_state`]; a placed one that has no resource yet with
/// its memory alone), anything else in a few words.
#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            // (Last, so that readers of the older lines still find
            // theirs: the level the view starts at, and how many it shows.)
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // SAFETY: 16 committed bytes of title memory.
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds())
        && let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>()
    {
        // SAFETY: an open list on a device that supports depth bounds.
        unsafe { l1.OMSetDepthBounds(min, max) };
    }
}

/// The frame [`PASS_FRAME_NANOS`] counts for, and the nanoseconds its runs
/// of the pass over textures picked by index took ([`texspk_pass_ms`]).
static PASS_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static PASS_FRAME_NANOS: AtomicU64 = AtomicU64::new(0);

/// Since the start: runs of that pass, under [`texspk_pass_ms`], that left
/// slots due for a later run.
static PASS_CAPPED: AtomicU64 = AtomicU64::new(0);

/// [`PASS_CAPPED`], for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn pass_capped() -> u64 {
    PASS_CAPPED.load(Ordering::Relaxed)
}

/// The milliseconds a frame's runs of the pass over textures picked by index
/// take together at most (`VICTORY_TEXSPK_PASS_MS=<n>`, 1 to 1000; unset or 0,
/// the default: each run within `VICTORY_TEXTURE_STAGE_MS` alone, as before;
/// with `VICTORY_AB` naming it, 8 or the variable's value, and none). The
/// slots left wait for the next frame's runs, as those past a run's time do
/// now; the runs before a bake keep their own budget.
///
/// Upstream trustno1-coder/VIctory-NVIDIA `texspk_pass_ms` (set to 8 by
/// KyleS98/VIctory-Neo's launcher): the pass runs several times a frame (its
/// own, and the early one at the frame's first draw), on a thread that records
/// the frame; walking through the world it took 2.2-2.7 s of each 5 seconds
/// in the stretches with frames over 50 ms. With 8 (RTX 4090, Ryzen 9
/// 7950X3D, DLSS Quality, no frame cap, the walking route of the first boat
/// mission) the mean went from 39.4 to 47.0 fps. What changes for the
/// picture: in such a burst a texture picked by index may show a frame or
/// more later (its slot shows what it showed until then). Check with
/// captures of a streaming stretch before keeping it.
fn texspk_pass_ms() -> Option<u64> {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| {
        std::env::var("VICTORY_TEXSPK_PASS_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map(|ms| ms.min(1000))
    });
    #[cfg(feature = "diagnostics")]
    let ms = match crate::ab::pick("VICTORY_TEXSPK_PASS_MS") {
        Some(true) => ms.or(Some(8)),
        Some(false) => None,
        None => ms,
    };
    ms
}

/// A run's time within the frame's cap of `cap_ms` milliseconds when the
/// frame's runs took `spent_ns` nanoseconds already: no more than `span`.
fn pass_span_left(span: std::time::Duration, cap_ms: u64, spent_ns: u64) -> std::time::Duration {
    let cap = std::time::Duration::from_millis(cap_ms);
    span.min(cap.saturating_sub(std::time::Duration::from_nanos(spent_ns)))
}

/// Per-frame texture staging byte budget scaled from the adapter's local VRAM
/// budget (`None` keeps the 192 MiB 12 GiB baseline).
fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    use super::staging_budget_per_frame;

    #[test]
    fn a_frames_pass_runs_share_the_texspk_cap() {
        use super::pass_span_left;
        use std::time::Duration;
        let ms = Duration::from_millis;
        // The first run of a frame: the run's own time, or the cap if less.
        assert_eq!(pass_span_left(ms(16), 8, 0), ms(8));
        assert_eq!(pass_span_left(ms(4), 8, 0), ms(4));
        // Later runs: what the frame has left.
        assert_eq!(pass_span_left(ms(16), 8, 5_000_000), ms(3));
        // Spent: nothing (the run stops at its first slot).
        assert_eq!(pass_span_left(ms(16), 8, 9_000_000), Duration::ZERO);
    }

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }
}

#[cfg(test)]
mod sample_mask_tests {
    use super::*;

    /// `OMSetSampleMaskX` (part 3's P9): the pixels of each quad the title's
    /// mask keeps reach the masked pixel shader's dword (`USER_PIXEL_MASK`) by
    /// their sample 0 bits; a mask that keeps every pixel's sample 0, and a
    /// list's reset, keep all four (draws then take the title's pipeline).
    #[test]
    fn the_sample_mask_reaches_the_masked_pixel_shader() {
        let word = |s: &State| s.host_word(false, victory_shader::emit::USER_PIXEL_MASK, 0, 0, None);
        let mut s = State::default();
        assert_eq!((s.pixel_mask, word(&s)), (None, 0xf));
        // The fade's complementary pairs.
        s.set_sample_mask(0x0000_ffff_ffff_0000);
        assert_eq!((s.pixel_mask, word(&s)), (Some(0b0110), 0b0110));
        s.set_sample_mask(0xffff_0000_0000_ffff);
        assert_eq!((s.pixel_mask, word(&s)), (Some(0b1001), 0b1001));
        s.set_sample_mask(0x0000_0000_0000_ffff);
        assert_eq!(word(&s), 0b0001);
        s.set_sample_mask(0);
        assert_eq!((s.pixel_mask, word(&s)), (Some(0), 0));
        // Every pixel's sample 0: no mask for the host.
        s.set_sample_mask(0x0001_0001_0001_0001);
        assert_eq!((s.pixel_mask, word(&s)), (None, 0xf));
        s.set_sample_mask(0x0000_ffff_ffff_0000);
        s.set_sample_mask(u64::MAX);
        assert_eq!((s.pixel_mask, word(&s)), (None, 0xf));
        s.set_sample_mask(0x0000_ffff_ffff_0000);
        s.masked_bound = true;
        s.reset(std::ptr::null());
        assert_eq!((s.pixel_mask, word(&s), s.masked_bound), (None, 0xf, false));
    }
}

#[cfg(test)]
mod direct_memo_tests {
    use super::DirectReady;

    /// (RAZDA4A-XEN 6d62e1f5's test.)
    #[test]
    fn a_direct_entry_is_the_same_only_if_all_it_depends_on_is() {
        let was = DirectReady { epoch: 5, frame: 9, tested: 0, stores: true, words: [1, 2, 3], depth: true };
        assert!(was.same(&DirectReady { depth: false, ..was }));
        assert!(!was.same(&DirectReady { epoch: 6, ..was }));
        assert!(!was.same(&DirectReady { frame: 10, ..was }));
        assert!(!was.same(&DirectReady { tested: 0x1000, ..was }));
        assert!(!was.same(&DirectReady { stores: false, ..was }));
        assert!(!was.same(&DirectReady { words: [1, 2, 4], ..was }));
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_few_emptied_fill_again_as_new() {
        for first in 0..8u32 {
            for second in 0..8u32 {
                let mut few: Few<u32, 2> = Few::default();
                (0..first).for_each(|i| few.push(i));
                few.clear();
                assert!(few.is_empty());
                (0..second).for_each(|i| few.push(100 + i));
                assert_eq!(few.to_vec(), (0..second).map(|i| 100 + i).collect::<Vec<_>>());
                assert_eq!(few.len(), second as usize);
            }
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}

#[cfg(test)]
mod hot_tests {
    use super::{HOT_FRAMES, RECHECK_FRAMES, hot_rule, next_look, next_look_at, painted_every, painted_note};

    /// A slot found changed is hot for [`HOT_FRAMES`] after its last change,
    /// then forgotten (`VICTORY_RECHECK_HOT`, cxchhh).
    #[test]
    fn a_changed_slot_is_hot_for_a_while() {
        let mut map = std::collections::HashMap::new();
        assert!(!hot_rule(&mut map, (1, 136), 10));
        map.insert((1, 136), 10);
        assert!(hot_rule(&mut map, (1, 136), 10));
        assert!(hot_rule(&mut map, (1, 136), 10 + HOT_FRAMES));
        assert!(!hot_rule(&mut map, (2, 136), 20), "another heap's slot");
        assert!(!hot_rule(&mut map, (1, 136), 11 + HOT_FRAMES));
        assert!(map.is_empty(), "forgotten once cold");
    }

    /// Hot: the next frame, the looks not counted; cold: the steps as before.
    #[test]
    fn the_next_look_of_a_hot_slot_is_the_next_frame() {
        assert_eq!(next_look(true, 2), (Some(1), 2));
        assert_eq!(next_look(false, 0), (Some(RECHECK_FRAMES[1]), 1));
        assert_eq!(next_look(false, 3), (Some(RECHECK_FRAMES[4]), 4));
        assert_eq!(next_look(false, 4), (None, 5));
    }

    /// Memory found painted keeps a look every `painted_every` frames once
    /// the schedule has ended, under any slot; other memory has no more
    /// looks; the count of looks never overflows.
    #[test]
    fn painted_memory_is_looked_at_for_good() {
        let (painted, other) = (0x7000_1234_0000u64, 0x7000_5678_0000u64);
        painted_note(painted);
        let every = painted_every();
        assert_eq!(every, 16, "the default");
        assert_eq!(next_look_at(false, 4, painted), (Some(every), 5));
        assert_eq!(next_look_at(false, 4, other), (None, 5));
        assert_eq!(next_look_at(false, 0, painted), (Some(RECHECK_FRAMES[1]), 1), "the schedule first");
        assert_eq!(next_look_at(true, 7, painted), (Some(1), 7), "hot first");
        assert_eq!(next_look_at(false, u8::MAX, painted), (Some(every), u8::MAX));
    }
}

// The image a hold of the reflections acts on (`crate::ambient` `hold`).
mod hold_views;
