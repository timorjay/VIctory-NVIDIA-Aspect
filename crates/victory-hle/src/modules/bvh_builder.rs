//! `XboxBvhBuilder.dll`: the console's ray-tracing structure builder, as the
//! title calls it. Not the 52 compute programs it records (those the layer
//! sees as dispatches, `victory_gpu::pipeline`), but the class in front of
//! them: one object the title makes at start, and seven of its functions,
//! which take Direct3D's own descriptions of what to build (geometry and
//! instances by address, where the structure goes, where its scratch memory
//! is, where a size is to be stored afterwards).
//!
//! Ported from Kemerd/Broadside-RT (`crates/victory-hle/src/modules/bvh_builder.rs`,
//! by Kemerd: first in 5caab90f, sizes fixed in 40afdd1c, in-place extents in
//! c73104c0; taken as of 3c6961eb), its native mode alone: what it adds for
//! `VICTORY_RT_HW` (DXR structures of our own), `VICTORY_BVH_STATS` (card
//! stamps and geometry counts), `VICTORY_BVH_SIZE_EARLY` and
//! `VICTORY_RT_GEOMETRY_READY` is not here.
//!
//! With `VICTORY_RT_NATIVE=1` (and the structure builder on,
//! `VICTORY_BVH_BUILDER=1`, which it is a layer of) the title's imports of
//! those seven are bound to the functions here ([`Interpose`]), which call the
//! title's own DLL and keep count: how many structures the title asks to be
//! built, unpacked and copied, and how long the DLL takes to record that on
//! the title's thread. Before a call is recorded, what the GPU side cannot
//! know from the dispatches is handed on: the length of every structure and
//! scratch memory (the builder's own size calculation), the slot each build
//! stores its compacted size at, and from it the length of a compacted copy
//! (a clone's is its source's) (`victory_gpu::structure_extent`). The
//! structures themselves are still built by the title's own programs,
//! translated, in place in the layer's copies of title memory on the card,
//! and walked by the title's own programs. Without the switch the imports are
//! bound as before and none of this is reached.
//!
//! `VICTORY_RT_TRACE=1` (with the switch) also logs the first calls of each
//! kind with the descriptions they were given, as dwords: the batched build's
//! description is the console's own and its layout is not public.
// The exported names are the title's.
#![allow(non_snake_case)]
// Title code calls these through its import table.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;

/// The DLL the title imports the builder from (it ships beside the
/// executable and is mapped like it).
pub const BUILDER_DLL: &str = "XboxBvhBuilder.dll";

// The seven functions, by their place in [`NAMES`].
const CONSTRUCT: usize = 0;
const DESTROY: usize = 1;
const BUILD: usize = 2;
const COPY: usize = 3;
const PREBUILD: usize = 4;
const REHYDRATE: usize = 5;
const MORTON: usize = 6;

/// What the title imports, as its import table spells them (retail build
/// 1.0.2.1; the DLL exports five more that the title does not use).
const NAMES: [&str; 7] = [
    "??0XboxBvhBuilder@@QEAA@PEAUID3D12Device11@@_N@Z",
    "??1XboxBvhBuilder@@QEAA@XZ",
    "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z",
    "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z",
    "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z",
    "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z",
    "?Set64BitMortonCodes@XboxBvhBuilder@@QEAAX_N@Z",
];

/// Short names for the log, in the same order.
const KINDS: [&str; 7] = ["construct", "destroy", "build", "copy", "prebuild", "rehydrate", "morton"];

/// The title's own functions, by [`NAMES`].
static ORIGINALS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

// Member functions of a class: the object first, then the arguments, in the
// host's one calling convention.
type Construct = unsafe extern "system" fn(*mut c_void, *mut c_void, u8) -> *mut c_void;
type Destroy = unsafe extern "system" fn(*mut c_void);
type Build = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void);
type Copy = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64, i32);
type Prebuild = unsafe extern "system" fn(*mut c_void, *const Inputs, *const c_void, *mut PrebuildInfo);
type Rehydrate = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const BuildDesc, *const u64) -> i32;
type Morton = unsafe extern "system" fn(*mut c_void, u8);

/// What is to be built, as Direct3D 12 describes it on every platform
/// (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`): top or bottom
/// level, build flags, how many instances or geometries, how they are laid
/// out, and where they are.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Inputs {
    kind: u32,
    flags: u32,
    count: u32,
    layout: u32,
    descs: u64,
}

/// One build or one unpacking (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`):
/// where the structure goes, what it is made of, the structure it updates or
/// is unpacked from, and its scratch memory. All title addresses.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BuildDesc {
    dest: u64,
    inputs: Inputs,
    source: u64,
    scratch: u64,
}

/// What a build needs at most (`D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO`):
/// bytes of the result, of scratch memory, and of scratch memory for an update.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PrebuildInfo {
    result: u64,
    scratch: u64,
    update_scratch: u64,
}

/// One build of a batch (`D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2`,
/// not public). Read off traced calls in Broadside-RT: every batch seen was
/// an array of 80-byte entries, each a [`BuildDesc`] followed by the facts the
/// title wants back about the structure once it is built.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BatchedDesc {
    build: BuildDesc,
    /// How many [`PostbuildDesc`] `postbuild` points at (1 in every call
    /// seen, of builds that allow compaction).
    postbuild_count: u32,
    /// Zero in every call seen (padding before the pointer).
    unused: u32,
    /// Memory of the title's (its stack, in the calls seen).
    postbuild: u64,
    /// Zero in every call seen.
    rest: [u64; 2],
}

/// A fact asked for about a built structure
/// (`D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC`): the
/// title address the builder's programs store it at, and which fact (0:
/// the size the structure compacts to). The title reads that address a
/// frame or two later and allocates the compacted copy by it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct PostbuildDesc {
    dest: u64,
    kind: u32,
    unused: u32,
}

const _: () = assert!(size_of::<Inputs>() == 24);
const _: () = assert!(size_of::<BuildDesc>() == 48);
const _: () = assert!(size_of::<BatchedDesc>() == 80);
const _: () = assert!(size_of::<PostbuildDesc>() == 16);
const _: () = assert!(size_of::<PrebuildInfo>() == 24);

// Direct3D 12's public values for what a build's inputs say.
const TOP_LEVEL: u32 = 0;
const BOTTOM_LEVEL: u32 = 1;
/// The build flag that asks for an update of an existing structure.
const PERFORM_UPDATE: u32 = 0x20;
// Direct3D 12's copy modes that say how long a copy is: a clone is as long
// as its source, a compaction as long as the size its build stored.
const COPY_CLONE: i32 = 0;
const COPY_COMPACT: i32 = 1;

/// `VICTORY_RT_NATIVE=1` with `VICTORY_BVH_BUILDER=1`: the title's ray
/// tracing with the builder's calls through here. Read once; the imports are
/// bound before the title runs.
///
/// In Broadside-RT the switch also asks for the builder's stages to run. Here
/// the builder switch also changes how the builder's programs translate
/// (`victory_shader::emit::bvh_builder`, part of the shader cache's key), so
/// the native mode is a layer of it and does not turn it on by itself: asked
/// for alone it says so once and the imports bind as before.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var_os("VICTORY_RT_NATIVE").as_deref(), std::env::var_os("VICTORY_BVH_BUILDER").as_deref()))
}

/// [`on`] of the two switches' values.
fn asked(native: Option<&std::ffi::OsStr>, builder: Option<&std::ffi::OsStr>) -> bool {
    let native = native.is_some_and(|v| v == "1");
    let builder = builder.is_some_and(|v| v == "1");
    if native && !builder {
        tracing::warn!(
            "ray tracing: VICTORY_RT_NATIVE=1 needs VICTORY_BVH_BUILDER=1 (the structure builder's stages and their \
             translation); the title's builder calls are bound as before"
        );
    }
    native && builder
}

/// `VICTORY_RT_TRACE=1`: the first calls of each kind are logged in full.
fn traced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_TRACE").is_some_and(|v| v == "1"))
}

/// Calls of each kind logged in full, at most.
const TRACED: u64 = 12;
/// Bytes of a description of unknown length that are logged, at most.
const PEEK: usize = 256;

/// Binds the title's imports of [`BUILDER_DLL`] to the functions here when
/// [`on`], keeping what `inner` binds them to (the title's own DLL) for them
/// to call; otherwise binds as `inner` does.
pub struct Interpose<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for Interpose<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if !dll.eq_ignore_ascii_case(BUILDER_DLL) || !on() {
            return found;
        }
        // Only what the title's DLL itself provides is wrapped: a stub for a
        // missing function has nothing behind it to call.
        match (&found, symbol) {
            (&Resolution::Found { address, provenance: Provenance::Title }, ImportSymbol::Name { name, .. }) => {
                match interpose(name, address) {
                    Some(ours) => Resolution::Found { address: ours, provenance: Provenance::Hle },
                    None => found,
                }
            }
            _ => found,
        }
    }
}

/// Keeps `original` as the title's `name` and gives ours, if we have one.
fn interpose(name: &str, original: usize) -> Option<usize> {
    let i = NAMES.iter().position(|n| *n == name)?;
    if original == 0 {
        return None;
    }
    ORIGINALS[i].store(original, Relaxed);
    let ours = [
        construct as *const () as usize,
        destroy as *const () as usize,
        build_batched as *const () as usize,
        copy_structure as *const () as usize,
        prebuild_info as *const () as usize,
        rehydrate_batched as *const () as usize,
        set_morton as *const () as usize,
    ][i];
    tracing::info!(
        kind = KINDS[i],
        original = format_args!("{original:#x}"),
        "ray tracing: the title's call of its structure builder goes through ours (VICTORY_RT_NATIVE)"
    );
    Some(ours)
}

fn original(i: usize) -> Option<*const ()> {
    let address = ORIGINALS.get(i)?.load(Relaxed);
    (address != 0).then_some(address as *const ())
}

/// Says once, when the title's imports are bound, how many of its seven
/// builder calls go through ours (with [`on`]; nothing without). The lengths
/// of structures and scratch memory come from the build call and the
/// prebuild function, the size slots from the build and the copy: a build of
/// the title that imports fewer leaves those incomplete, and the log should
/// say so at the start and not by what goes wrong later.
pub fn bound() {
    if !on() {
        return;
    }
    let missing: Vec<&str> = KINDS.iter().enumerate().filter(|(i, _)| original(*i).is_none()).map(|(_, kind)| *kind).collect();
    if missing.is_empty() {
        tracing::info!(
            "ray tracing: all seven of the title's builder calls go through ours (VICTORY_RT_NATIVE, on the structure \
             builder of VICTORY_BVH_BUILDER)"
        );
    } else {
        tracing::warn!(
            bound = KINDS.len() - missing.len(),
            missing = ?missing,
            "ray tracing: not all seven of the title's builder calls go through ours (another build of the title, or one that \
             does not import them from its own library): the lengths and the size slots the layer takes from the missing calls \
             are then incomplete (VICTORY_RT_NATIVE)"
        );
    }
}

/// One of ours was called and the title's own function `i` is not there to
/// call (it should not happen: an import is bound to ours only with the
/// title's kept). Said once a kind; the caller then returns without it.
fn unbound(i: usize) {
    static SAID: [AtomicBool; 7] = [const { AtomicBool::new(false) }; 7];
    let Some(said) = SAID.get(i) else { return };
    if !said.swap(true, Relaxed) {
        tracing::error!(kind = KINDS[i], "ray tracing: the title's own builder function is not bound; its call is left out");
    }
}

/// Since the last report: calls of each kind, the structures they named, and
/// the time the title's DLL took for them on the calling thread (ns).
struct Counts {
    calls: [AtomicU64; 7],
    structures: [AtomicU64; 7],
    nanos: [AtomicU64; 7],
    /// Calls of each kind since the start (for [`TRACED`]).
    ever: [AtomicU64; 7],
}

static COUNTS: Counts = Counts {
    calls: [const { AtomicU64::new(0) }; 7],
    structures: [const { AtomicU64::new(0) }; 7],
    nanos: [const { AtomicU64::new(0) }; 7],
    ever: [const { AtomicU64::new(0) }; 7],
};

/// Since the last line: what the builds were made of and the copies by mode
/// (0 to 4: clone, compact, decode, serialise, deserialise; then any other),
/// from what the calls were handed.
struct Made {
    bottom: AtomicU64,
    top: AtomicU64,
    updates: AtomicU64,
    instances: AtomicU64,
    copies: [AtomicU64; 6],
    /// Copies sized: compactions by their slot, clones by their source.
    sized: AtomicU64,
}

static MADE: Made = Made {
    bottom: AtomicU64::new(0),
    top: AtomicU64::new(0),
    updates: AtomicU64::new(0),
    instances: AtomicU64::new(0),
    copies: [const { AtomicU64::new(0) }; 6],
    sized: AtomicU64::new(0),
};

/// Our own time on the title's threads around its builder calls (ns): the
/// lengths asked again and the size slots kept for each batch, and each
/// copy's length looked up.
static OURS_NANOS: AtomicU64 = AtomicU64::new(0);

/// When the counts were last reported, and the frame then.
static REPORTED: Mutex<Option<Instant>> = Mutex::new(None);
static REPORTED_FRAME: AtomicU64 = AtomicU64::new(0);
/// How often they are.
const REPORT: Duration = Duration::from_secs(10);

/// `took` as nanoseconds for the sums.
fn nanos(took: Duration) -> u64 {
    u64::try_from(took.as_nanos()).unwrap_or(u64::MAX)
}

/// Notes a call of kind `i` that named `structures` and took `took`.
fn note(i: usize, structures: u64, took: Duration) {
    if i >= KINDS.len() {
        return;
    }
    COUNTS.calls[i].fetch_add(1, Relaxed);
    COUNTS.structures[i].fetch_add(structures, Relaxed);
    COUNTS.nanos[i].fetch_add(nanos(took), Relaxed);
    report();
}

/// Whether this call of kind `i` is logged in full (the first of them, with
/// `VICTORY_RT_TRACE=1`).
fn first(i: usize) -> bool {
    let Some(ever) = COUNTS.ever.get(i) else { return false };
    let n = ever.fetch_add(1, Relaxed);
    traced() && n < TRACED
}

/// Every ten seconds, the standing line: what the title asked of the builder
/// since the last one and what was traced with it, a second and a frame, and
/// what recording it cost the calling threads, in the title's library and in
/// our own code around it.
fn report() {
    // (Not waited for: another thread's call reports as well.)
    let Ok(mut last) = REPORTED.try_lock() else { return };
    let now = Instant::now();
    let since = match *last {
        Some(at) => now.duration_since(at),
        None => {
            *last = Some(now);
            REPORTED_FRAME.store(victory_gpu::frames_begun(), Relaxed);
            return;
        }
    };
    if since < REPORT {
        return;
    }
    *last = Some(now);
    drop(last);
    let seconds = since.as_secs_f64().max(1e-3);
    let frame = victory_gpu::frames_begun();
    let frames = frame.saturating_sub(REPORTED_FRAME.swap(frame, Relaxed)).max(1) as f64;
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let (built, unpacked) = (take(&COUNTS.structures[BUILD]), take(&COUNTS.structures[REHYDRATE]));
    let (bottom, top, updates, instances) = (take(&MADE.bottom), take(&MADE.top), take(&MADE.updates), take(&MADE.instances));
    let copies = [0, 1, 2, 3, 4, 5].map(|mode| take(&MADE.copies[mode]));
    let sized = take(&MADE.sized);
    // Tracing itself: the dispatches and draws whose programs read title
    // memory by address (counted by the GPU side).
    let [walks, draws] = victory_gpu::structures_walked();
    let calls: u64 = [BUILD, REHYDRATE, PREBUILD, COPY].iter().map(|&i| take(&COUNTS.calls[i])).sum();
    let library: u64 = COUNTS.nanos.iter().map(take).sum();
    let ours = take(&OURS_NANOS);
    let a_frame = |n: u64| n as f64 / frames;
    tracing::info!(
        "ray tracing (VICTORY_RT_NATIVE), over {frames:.0} frames in {seconds:.1} s: structures built {:.1}/s ({:.2} a frame: \
         {:.2} bottom, {:.2} top, {:.2} of them updates), {:.0} instances a top level; unpacked {:.1}/s; copies a frame: \
         compact {:.2}, clone {:.2}, other {:.2} ({} sized by the calls); traced: {:.1} dispatches and {:.1} draws a frame read \
         by address; {:.1} calls/s of the builder, {:.3} ms/s in the title's library and {:.3} ms/s in ours, on the title's threads",
        built as f64 / seconds,
        a_frame(built),
        a_frame(bottom),
        a_frame(top),
        a_frame(updates),
        instances as f64 / top.max(1) as f64,
        unpacked as f64 / seconds,
        a_frame(copies[1]),
        a_frame(copies[0]),
        a_frame(copies[2..].iter().sum()),
        sized,
        a_frame(walks),
        a_frame(draws),
        calls as f64 / seconds,
        library as f64 / 1e6 / seconds,
        ours as f64 / 1e6 / seconds,
    );
}

/// The bytes at `at` up to the end of its 4 KiB page, `most` of them at most:
/// what of a description can be read without knowing how long it is.
fn peek<'a>(at: *const u8, most: usize) -> &'a [u8] {
    if at.is_null() {
        return &[];
    }
    let left = 4096 - (at as usize & 4095);
    // SAFETY: a description the title passes is readable at `at`, and a page
    // that is readable at one byte is readable to its end.
    unsafe { std::slice::from_raw_parts(at, left.min(most)) }
}

/// `bytes` as dwords, eight to a line, each line with its byte offset.
fn dwords(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    for (line, row) in bytes.chunks(32).enumerate() {
        let _ = write!(text, "\n    +{:#05x}:", line * 32);
        for word in row.chunks_exact(4) {
            let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            let _ = write!(text, " {word:08x}");
        }
    }
    text
}

/// The title's builder object is made: `flag` is the constructor's second
/// argument (not named publicly).
extern "system" fn construct(this: *mut c_void, device: *mut c_void, flag: u8) -> *mut c_void {
    let Some(f) = original(CONSTRUCT) else {
        tracing::error!("ray tracing: the structure builder's constructor is not bound; the title's object is left as it is");
        return this;
    };
    let started = Instant::now();
    // SAFETY: the title's own constructor, with the title's arguments.
    let made = unsafe { std::mem::transmute::<*const (), Construct>(f)(this, device, flag) };
    note(CONSTRUCT, 0, started.elapsed());
    tracing::info!(
        object = format_args!("{:#x}", this as usize),
        device = format_args!("{:#x}", device as usize),
        flag,
        "ray tracing: the title made its structure builder"
    );
    made
}

extern "system" fn destroy(this: *mut c_void) {
    let Some(f) = original(DESTROY) else {
        unbound(DESTROY);
        return;
    };
    let started = Instant::now();
    // SAFETY: the title's own destructor, on the title's object.
    unsafe { std::mem::transmute::<*const (), Destroy>(f)(this) };
    note(DESTROY, 0, started.elapsed());
}

/// `count` builds recorded on `list`, described by the console's batched
/// descriptions at `descs` ([`BatchedDesc`]; when traced, the first of
/// them are logged as read and as dwords, with the facts each asks back).
extern "system" fn build_batched(this: *mut c_void, list: *mut c_void, count: u32, descs: *const c_void) {
    let Some(f) = original(BUILD) else {
        unbound(BUILD);
        return;
    };
    if first(BUILD) {
        trace_build(list, count, descs);
    }
    // (Timed as ours: the library's size calculation is asked a second time
    // in there, per build, and that call is in no other number.)
    let ours = Instant::now();
    extents(this, descs.cast(), count);
    OURS_NANOS.fetch_add(nanos(ours.elapsed()), Relaxed);
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Build>(f)(this, list, count, descs) };
    note(BUILD, u64::from(count), started.elapsed());
}

/// With `VICTORY_RT_TRACE=1`, one of the first build calls: its first
/// descriptions as read and as dwords, the facts each asks back, and the
/// start of what the first build is made of.
fn trace_build(list: *mut c_void, count: u32, descs: *const c_void) {
    let shown = (count as usize).min(4);
    let batch = descs.cast::<BatchedDesc>();
    // SAFETY: `count` descriptions at `descs`, as the title says; null is skipped.
    let some: Vec<BatchedDesc> =
        if batch.is_null() { Vec::new() } else { (0..shown).map(|n| unsafe { batch.add(n).read_unaligned() }).collect() };
    // What each asks back: read through `peek`, which stops at the end of
    // the page (the count is the title's and is not trusted).
    let asked: Vec<Vec<PostbuildDesc>> = some.iter().map(postbuild_facts).collect();
    tracing::info!(
        list = format_args!("{:#x}", list as usize),
        count,
        descs = format_args!("{:#x}", descs as usize),
        some = format_args!("{some:x?}"),
        asked = format_args!("{asked:x?}"),
        "ray tracing trace: build batched{}",
        dwords(peek(descs.cast(), PEEK))
    );
    if let Some(first) = some.first() {
        let at = first.build.inputs.descs;
        let mut made_of = [0u8; PEEK];
        let len = PEEK.min(4096 - (at & 4095) as usize);
        let inputs =
            if victory_gpu::read_title_memory(at, &mut made_of[..len]) { dwords(&made_of[..len]) } else { " (not readable)".to_string() };
        tracing::info!(
            kind = first.build.inputs.kind,
            count = first.build.inputs.count,
            layout = first.build.inputs.layout,
            "ray tracing trace: the first build's inputs{inputs}"
        );
    }
}

/// The facts a batched description asks back, read to the end of their page
/// at most (four at most).
fn postbuild_facts(desc: &BatchedDesc) -> Vec<PostbuildDesc> {
    peek(desc.postbuild as *const u8, (desc.postbuild_count as usize).min(4) * size_of::<PostbuildDesc>())
        .chunks_exact(size_of::<PostbuildDesc>())
        // SAFETY: sixteen readable bytes, read unaligned as plain integers.
        .map(|c| unsafe { c.as_ptr().cast::<PostbuildDesc>().read_unaligned() })
        .collect()
}

/// Builds of one batch looked at for their extents, at most (the title's
/// batches are of 16).
const BATCH_MOST: u32 = 4096;

/// By a built structure's address: the title address its build was told to
/// store the compacted size at (the first fact of its `PostbuildDesc`s that
/// is of kind 0). Read again when the structure is copied.
static SIZE_SLOTS: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());
/// Slots kept at most; past it all are let go (a copy whose slot is not
/// known is sized by the GPU side's guess, as without this).
const SLOTS_MOST: usize = 1 << 16;

/// Files the size slot a build names under the structure's address.
///
/// A build that names no slot lets go of the one an earlier build at the same
/// address named: structure memory is reused, and a copy of this structure
/// would otherwise be sized by what the other one's slot holds, another
/// structure's size. An update in place (`PERFORM_UPDATE`, its source its
/// own address) is not another structure: it is the one the slot was named
/// for, nothing in the update writes the slot, and the title's compaction of
/// it can come a frame or two after it, so its slot is kept.
fn note_slot(slots: &mut BTreeMap<u64, u64>, build: &BuildDesc, slot: Option<u64>) {
    if let Some(at) = slot {
        // (Past the most kept, all are let go, as `SLOTS_MOST` says.)
        if slots.len() >= SLOTS_MOST {
            slots.clear();
        }
        slots.insert(build.dest, at);
        return;
    }
    let in_place = build.inputs.flags & PERFORM_UPDATE != 0 && build.source == build.dest;
    if !in_place {
        slots.remove(&build.dest);
    }
}

/// The bytes the title's bottom level at `dest` is keyed by: an update over
/// itself keeps the extent it already has (`held`), at most the fresh
/// build's size (a compacted structure updated in place still takes its
/// compacted bytes; keyed by the fresh size, its extent would reach over the
/// next compacted structure packed behind it). Anything else is the
/// builder's size.
fn kept_extent(kind: u32, flags: u32, dest: u64, source: u64, fresh: u64, held: Option<u64>) -> u64 {
    let in_place = kind == BOTTOM_LEVEL && flags & PERFORM_UPDATE != 0 && dest != 0 && source == dest;
    match held {
        Some(had) if in_place && had != 0 && fresh != 0 => had.min(fresh),
        _ => fresh,
    }
}

/// Tells the GPU side how long each structure and each scratch memory of a
/// batch is, before the builder's dispatches for it are recorded
/// (`victory_gpu::structure_extent`): the dispatches name both by their
/// start alone. The lengths are the builder's own, from the calculation the
/// title used to allocate them (asked again here: it runs on the CPU and
/// records nothing). What the batch is made of is counted for the standing
/// line (levels, updates, a top level's instances).
fn extents(this: *mut c_void, batch: *const BatchedDesc, count: u32) {
    let Some(sizes) = original(PREBUILD) else {
        // (No lengths and no slots for this batch: said, since every copy
        // and every root view of it is then sized by a guess.)
        unbound(PREBUILD);
        return;
    };
    if batch.is_null() {
        return;
    }
    let (mut bottom, mut top, mut updates, mut instances) = (0u64, 0u64, 0u64, 0u64);
    for n in 0..count.min(BATCH_MOST) as usize {
        // SAFETY: `count` descriptions at `batch`, as the title says.
        let desc = unsafe { batch.add(n).read_unaligned() };
        let build = desc.build;
        if build.dest == 0 {
            continue;
        }
        // Where the compacted size is to be stored, for the copy to come.
        let slot = postbuild_facts(&desc).into_iter().find(|fact| fact.kind == 0 && fact.dest != 0);
        note_slot(&mut SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()), &build, slot.map(|fact| fact.dest));
        let mut needs = PrebuildInfo::default();
        // SAFETY: the title's own function, as the title calls it (no stream
        // description in any call seen), on a copy of the title's inputs.
        unsafe { std::mem::transmute::<*const (), Prebuild>(sizes)(this, &raw const build.inputs, std::ptr::null(), &raw mut needs) };
        // (An update over itself keeps the extent it already has.)
        let len = kept_extent(build.inputs.kind, build.inputs.flags, build.dest, build.source, needs.result, victory_gpu::structure_extent_at(build.dest));
        victory_gpu::structure_extent(build.dest, len);
        if build.scratch != 0 {
            // (An update has a scratch size of its own; the larger covers both.)
            victory_gpu::structure_extent(build.scratch, needs.scratch.max(needs.update_scratch));
        }
        match build.inputs.kind {
            TOP_LEVEL => {
                top += 1;
                instances += u64::from(build.inputs.count);
            }
            BOTTOM_LEVEL => bottom += 1,
            _ => {}
        }
        if build.inputs.flags & PERFORM_UPDATE != 0 && build.source != 0 {
            updates += 1;
        }
    }
    MADE.bottom.fetch_add(bottom, Relaxed);
    MADE.top.fetch_add(top, Relaxed);
    MADE.updates.fetch_add(updates, Relaxed);
    MADE.instances.fetch_add(instances, Relaxed);
}

/// A structure copied (or compacted, by `mode`) from `source` to `dest`, both
/// title addresses, recorded on `list`.
extern "system" fn copy_structure(this: *mut c_void, list: *mut c_void, dest: u64, source: u64, mode: i32) {
    let Some(f) = original(COPY) else {
        unbound(COPY);
        return;
    };
    if first(COPY) {
        tracing::info!(
            list = format_args!("{:#x}", list as usize),
            dest = format_args!("{dest:#x}"),
            source = format_args!("{source:#x}"),
            mode,
            "ray tracing trace: copy"
        );
    }
    // The copy's length, by its mode. A compaction is as long as the
    // compacted size the title read back from the slot its build named
    // (`SIZE_SLOTS`); the GPU side reads it there. A clone is as long as its
    // source, by Direct3D's contract. The other modes (decode, serialise,
    // deserialise) write layouts whose length nothing here asks: nothing is
    // noted and their dispatches are sized by the guess. (Only compactions
    // were seen in Broadside-RT's traces: 204 copies, all mode 1.)
    let ours = Instant::now();
    let sized = match mode {
        COPY_COMPACT => {
            let slot = SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).get(&source).copied().unwrap_or(0);
            victory_gpu::structure_copied(dest, source, slot)
        }
        COPY_CLONE => {
            let whole = victory_gpu::structure_extent_from(source);
            if let Some(whole) = whole {
                victory_gpu::structure_extent(dest, whole);
            }
            whole
        }
        _ => None,
    };
    OURS_NANOS.fetch_add(nanos(ours.elapsed()), Relaxed);
    let by_mode = usize::try_from(mode).ok().filter(|m| *m <= 4).unwrap_or(5);
    MADE.copies[by_mode].fetch_add(1, Relaxed);
    MADE.sized.fetch_add(u64::from(sized.is_some()), Relaxed);
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Copy>(f)(this, list, dest, source, mode) };
    note(COPY, 1, started.elapsed());
}

/// The sizes a build of `inputs` needs at most, stored at `info` (computed
/// on the CPU by the title's DLL; nothing is recorded).
extern "system" fn prebuild_info(this: *mut c_void, inputs: *const Inputs, stream: *const c_void, info: *mut PrebuildInfo) {
    let Some(f) = original(PREBUILD) else {
        // (Nothing is stored at `info`: the title is not told sizes we do not know.)
        unbound(PREBUILD);
        return;
    };
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Prebuild>(f)(this, inputs, stream, info) };
    note(PREBUILD, 1, started.elapsed());
    if first(PREBUILD) {
        // SAFETY: the title's description, read where it is; null is skipped.
        let asked = (!inputs.is_null()).then(|| unsafe { inputs.read_unaligned() });
        // SAFETY: what the title's function has just stored; null is skipped.
        let needs = (!info.is_null()).then(|| unsafe { info.read_unaligned() });
        tracing::info!(
            ?asked,
            ?needs,
            stream = format_args!("{:#x}", stream as usize),
            "ray tracing trace: prebuild info{}",
            dwords(peek(stream.cast(), 64))
        );
    }
}

/// `count` packed structures unpacked, recorded on `list`: each of `descs`
/// names where the packed bytes are and where the structure goes; `more` is
/// an array of one value a structure (not named publicly).
extern "system" fn rehydrate_batched(this: *mut c_void, list: *mut c_void, count: u32, descs: *const BuildDesc, more: *const u64) -> i32 {
    // (E_NOTIMPL: the title is told the structures were not unpacked.)
    let Some(f) = original(REHYDRATE) else {
        unbound(REHYDRATE);
        return 0x8000_4001_u32 as i32;
    };
    if first(REHYDRATE) {
        let shown = (count as usize).min(4);
        // SAFETY: `count` descriptions at `descs`, as the title says; null is skipped.
        let some: Vec<BuildDesc> =
            if descs.is_null() { Vec::new() } else { (0..shown).map(|n| unsafe { descs.add(n).read_unaligned() }).collect() };
        tracing::info!(
            list = format_args!("{:#x}", list as usize),
            count,
            ?some,
            "ray tracing trace: rehydrate batched, descriptions then the second array{}{}",
            dwords(peek(descs.cast(), shown * size_of::<BuildDesc>())),
            dwords(peek(more.cast(), shown * 8))
        );
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    let result = unsafe { std::mem::transmute::<*const (), Rehydrate>(f)(this, list, count, descs, more) };
    note(REHYDRATE, u64::from(count), started.elapsed());
    if result < 0 {
        tracing::warn!(result = format_args!("{result:#x}"), count, "ray tracing: the title's builder refused to unpack structures");
    }
    result
}

extern "system" fn set_morton(this: *mut c_void, wide: u8) {
    let Some(f) = original(MORTON) else {
        unbound(MORTON);
        return;
    };
    // (The title sets it around every batch: only the first few are logged.)
    if first(MORTON) {
        tracing::info!(wide, "ray tracing trace: the title sets the builder's Morton codes to 64 bits (1) or 32 (0)");
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Morton>(f)(this, wide) };
    note(MORTON, 0, started.elapsed());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    struct Fixed;
    impl ImportResolver for Fixed {
        fn resolve(&self, dll: &str, _: &ImportSymbol) -> Resolution {
            if dll.eq_ignore_ascii_case(BUILDER_DLL) {
                Resolution::Found { address: 0x1234, provenance: Provenance::Title }
            } else {
                Resolution::Missing
            }
        }
    }

    /// Without the switch the title's imports bind as before, whatever their
    /// name; the names we serve are the seven the title imports.
    #[test]
    fn without_the_switch_the_titles_own_binds() {
        let name = |n: &str| ImportSymbol::Name { hint: 0, name: n.into() };
        let interposed = Interpose { inner: &Fixed };
        // (The test process has no VICTORY_RT_NATIVE.)
        assert!(!on());
        for n in NAMES {
            assert_eq!(
                interposed.resolve("XBOXBVHBUILDER.DLL", &name(n)),
                Resolution::Found { address: 0x1234, provenance: Provenance::Title }
            );
        }
        assert_eq!(interposed.resolve("other.dll", &name(NAMES[BUILD])), Resolution::Missing);
        assert_eq!(interpose("?CpuValidateResultX@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z", 1), None);
        assert_eq!(interpose(NAMES[MORTON], 0), None);
        assert!(interpose(NAMES[MORTON], 0x5678).is_some());
        assert_eq!(original(MORTON), Some(0x5678 as *const ()));
        ORIGINALS[MORTON].store(0, Relaxed);
    }

    /// The native mode is a layer of the structure builder: on only with both
    /// switches exactly "1".
    #[test]
    fn the_native_mode_needs_the_builder() {
        let one = Some(OsStr::new("1"));
        assert!(asked(one, one));
        assert!(!asked(one, None));
        assert!(!asked(one, Some(OsStr::new("0"))));
        assert!(!asked(None, one));
        assert!(!asked(Some(OsStr::new("on")), one));
    }

    /// A description of unknown length is read to the end of its page and no
    /// further, and shown as dwords with their offsets.
    #[test]
    fn a_description_is_read_to_the_end_of_its_page() {
        let page = vec![0u8; 8192];
        let start = page.as_ptr() as usize;
        // The last 8 bytes of a 4 KiB page inside the allocation.
        let edge = ((start + 4095) & !4095) + 4096 - 8;
        assert!(edge + 8 <= start + page.len());
        assert_eq!(peek(edge as *const u8, PEEK).len(), 8);
        assert_eq!(peek(std::ptr::null(), PEEK).len(), 0);
        assert_eq!(dwords(&[1, 0, 0, 0, 0xff, 0xff, 0, 0x80]), "\n    +0x000: 00000001 8000ffff");
    }

    /// An update over itself keeps the extent it has (at most the fresh
    /// build's size); anything else is the builder's size.
    #[test]
    fn an_update_in_place_keeps_its_extent() {
        let up = PERFORM_UPDATE | 0x2;
        let d = 0xd_6c29_0000u64;
        assert_eq!(kept_extent(BOTTOM_LEVEL, up, d, d, 9216, Some(3584)), 3584);
        assert_eq!(kept_extent(BOTTOM_LEVEL, up, d, d, 9216, Some(12288)), 9216);
        assert_eq!(kept_extent(BOTTOM_LEVEL, up, d, d, 9216, None), 9216);
        assert_eq!(kept_extent(BOTTOM_LEVEL, 0x2, d, d, 9216, Some(3584)), 9216);
        assert_eq!(kept_extent(BOTTOM_LEVEL, up, d, d + 64, 9216, Some(3584)), 9216);
        assert_eq!(kept_extent(TOP_LEVEL, up, d, d, 9216, Some(3584)), 9216);
        assert_eq!(kept_extent(BOTTOM_LEVEL, up, d, d, 0, Some(3584)), 0);
    }

    /// A build's slot is filed by its structure; one that names none lets the
    /// old slot go unless it updates itself in place.
    #[test]
    fn size_slots_follow_their_structure() {
        let inputs = Inputs { kind: BOTTOM_LEVEL, flags: 0, count: 1, layout: 0, descs: 0 };
        let build = BuildDesc { dest: 0x1_0000_0000, inputs, source: 0, scratch: 0 };
        let mut slots = BTreeMap::new();
        note_slot(&mut slots, &build, Some(0x2_0000_0000));
        assert_eq!(slots.get(&build.dest), Some(&0x2_0000_0000));
        let in_place = BuildDesc { source: build.dest, inputs: Inputs { flags: PERFORM_UPDATE, ..inputs }, ..build };
        note_slot(&mut slots, &in_place, None);
        assert_eq!(slots.get(&build.dest), Some(&0x2_0000_0000));
        note_slot(&mut slots, &build, None);
        assert!(slots.is_empty());
    }
}
