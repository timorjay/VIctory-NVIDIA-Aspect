//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(windows)]
/// The on-card tests' D3D12 runtime: Microsoft's, beside the diag build
/// (`build.rs` `test_agility`; the version `apps/victory` exports).
#[cfg(all(test, victory_test_agility))]
#[allow(non_upper_case_globals)]
mod test_agility {
    #[unsafe(no_mangle)]
    pub static D3D12SDKVersion: u32 = 620;

    #[repr(transparent)]
    pub struct SdkPath(*const std::ffi::c_char);
    // SAFETY: the pointer addresses an immutable static C string.
    unsafe impl Sync for SdkPath {}

    /// From `<target>/<profile>/deps`, where test executables are made.
    #[unsafe(no_mangle)]
    pub static D3D12SDKPath: SdkPath = SdkPath(c"..\\..\\diag\\D3D12\\".as_ptr());

    /// The test executable exports both, as the system loader reads them:
    /// a directive to the linker from this object, not a build script's
    /// link argument (that would reach the crate's other linked targets).
    #[unsafe(link_section = ".drectve")]
    #[used]
    static EXPORTS: [u8; 61] = *b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA      ";
}

mod ambient;
// The title's threads waiting for the card, by what they wait with, and frames in flight (VICTORY_CARD_WAITS).
#[cfg(windows)]
pub mod cardwait;
#[cfg(windows)]
mod barrier_idle;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(all(windows, feature = "harness", not(feature = "diagnostics")))]
mod harness;
pub mod console;
// LOCAL (port of fxceless): Series S interface plane laid over the game (VICTORY_COMPOSE=1).
#[cfg(windows)]
mod compose;
// Counters added to at every draw, by many threads (list review RC-4).
mod striped;
// What the host device and Windows offer, logged once (list item N1).
#[cfg(windows)]
mod census;
// Title memory by the class its protection asked for; the guards' work per class (plan item M2).
#[cfg(all(windows, any(test, feature = "diagnostics")))]
mod classes;
// The title's write-back loops as the loader records them, against the guards (plan item M2).
#[cfg(windows)]
mod flushes;
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;
// The barriers recorded into host lists per frame, by kind and place.
#[cfg(all(windows, feature = "diagnostics"))]
mod barrier_census;
#[cfg(all(windows, feature = "diagnostics"))]
mod faultbook;
// The busiest threads every sixth memory line (list item P1).
#[cfg(all(windows, feature = "diagnostics"))]
mod threadmeter;
#[cfg(windows)]
mod cores;
// The runtime's own heap: mimalloc, or VICTORY_ALLOCATOR=system (list item B10).
#[cfg(windows)]
mod heap;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
mod draw;
// The driver's background shader work off while the world draws (VICTORY_D3D12_BACKGROUND=world).
#[cfg(windows)]
mod driver_background;
// The lengths the title's structure-builder calls name (VICTORY_RT_NATIVE, Kemerd/Broadside-RT).
#[cfg(windows)]
mod extents;
pub mod dxgi;
pub mod fence;
pub mod frame;
#[cfg(all(windows, feature = "diagnostics"))]
mod book;
// The heaps' records asked for at the title's submit (VICTORY_HEAP_SYNC_AT_SUBMIT).
#[cfg(windows)]
mod heap_marks;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod indirect;
// Mesh draws launched by an amplification stage of ours (VICTORY_MESH_LAUNCH).
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod inplace;
#[cfg(windows)]
mod land;
#[cfg(windows)]
mod masked;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod picked;
#[cfg(windows)]
mod pool;
#[cfg(windows)]
mod priority;
#[cfg(all(windows, feature = "diagnostics"))]
mod popwatch;
#[cfg(windows)]
mod primitive;
pub mod query;
// The title's waits after nothing that writes, owed to the next write (VICTORY_QUIET_WAITS).
#[cfg(windows)]
mod quiet_waits;
pub mod queue;
#[cfg(all(windows, feature = "diagnostics"))]
pub mod replay;
pub mod resource;
pub mod root;
#[cfg(windows)]
mod runs;
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod shadow;
#[cfg(windows)]
mod tiles;
pub mod signature;
// What the title's slow list calls are (VICTORY_SLOW_CALLS for their parts).
#[cfg(windows)]
mod slow_calls;
// Our threads' spinning and polling, cut and counted (VICTORY_SPIN_LESS, docs/spin-audit.md).
#[cfg(windows)]
pub mod spins;
mod switch;
#[cfg(all(windows, feature = "diagnostics"))]
mod ab;
mod pagefile;
#[cfg(windows)]
mod tdr;
#[cfg(windows)]
mod texture;
pub mod timeline;
#[cfg(windows)]
pub mod titlewrite;
// Delays on the title's threads and its cheaper runtime calls, counted (VICTORY_PAD_TITLE_SUBMIT_US, VICTORY_PAD_HLE).
#[cfg(all(windows, feature = "diagnostics"))]
pub mod titlecalls;
// The title's mapping calls: kernel calls made and left out, time on its threads (VICTORY_MAP_*).
#[cfg(all(windows, feature = "diagnostics"))]
pub mod mapcalls;
#[cfg(windows)]
mod upload;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod wc;
#[cfg(windows)]
mod texback;
// Fence signals and bottom-of-pipe writes by what they carry, and their wait behind the landing (plan item M4).
#[cfg(any(test, all(windows, feature = "diagnostics")))]
mod told;

#[cfg(windows)]
pub use host::on_failure;

/// Lets go of the memory the layer keeps only for reuse (spare list scratch,
/// spare send memory, the snapshot pool, empty blocks of small buffers): for
/// a commit of the title's memory that the system refused at its commit
/// limit, which is tried once
/// more if this freed anything (the research report on
/// trustno1-coder/VIctory-NVIDIA, its pull request 1118: a null the title
/// got there crashed 16 GB PCs while the world streamed). The bytes let go.
///
/// What goes is held by no list that has not run; it was kept against a
/// shader reading past its view into memory given back moments before
/// (`keep_freed`), a smaller risk than the title's crash on a null.
#[cfg(windows)]
pub fn free_spare_memory() -> u64 {
    let bytes = host::let_go_spare_chunks()
        + host::let_go_spare_sends()
        + shadow::let_go_snapshot_pool()
        + pool::small::let_go_empty();
    if bytes > 0 {
        tracing::warn!(mb = bytes >> 20, "at the system's commit limit: the memory kept for reuse is let go");
    }
    bytes
}

/// The title pinned one of its threads to processors (`VICTORY_HELPER_CPUS=auto`
/// keeps helpers off them).
#[cfg(windows)]
pub use cores::{title_affinity, title_mask_spread};

/// Whether `switch` is on now, if it is one of those `VICTORY_AB` turns on and
/// off while the title runs (`ab`).
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

/// The number of `switch` among those `VICTORY_AB` turns on and off while the
/// title runs, if it is one: for a switch of another crate's, read once and
/// then asked with [`switch_on`] (as `crate::asked!` does), not by name.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switch_bit(switch: &str) -> Option<u32> {
    ab::bit(switch)
}

/// Whether the switch of that number ([`switch_bit`]) is on now.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switch_on(bit: u32) -> bool {
    ab::on(bit)
}

/// The umbrella of the performance sweep's lower-scored items
/// (`VICTORY_SWEEP_LOW=1`), for another crate's items: each is on with its
/// own switch or with this.
#[cfg(windows)]
pub fn sweep_low() -> bool {
    switch::sweep_low()
}

/// How long every frame presented has run 500 draws or more, without a
/// break: the title's world is shown (`capture::world_for`). Zero at its
/// start screen, videos, menus and loading screens.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn world_shown_for() -> std::time::Duration {
    capture::world_for()
}

/// [`world_shown_for`] in a build with `harness` and without `diagnostics`.
#[cfg(all(windows, feature = "harness", not(feature = "diagnostics")))]
pub fn world_shown_for() -> std::time::Duration {
    harness::world_for()
}

/// What the frame is at (`copystat::phase`), for the sampling profiler.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}
#[cfg(windows)]
pub use extents::{
    frames_begun, read_title_memory, structure_copied, structure_extent, structure_extent_at, structure_extent_from,
    structures_walked,
};
#[cfg(windows)]
pub use flushes::{Drain as FlushDrain, use_records as use_flush_records};
#[cfg(windows)]
pub use wc::{title_memory_class,title_memory_gpu_read_only, title_memory_protected, title_memory_unprotected};
#[cfg(windows)]
pub use inplace::{PoolCommit, title_memory_freeing, title_memory_section, title_memory_section_gone, title_memory_view, uma_pool, uma_pool_reserved_slab};
#[cfg(windows)]
pub use watch::{
    kernel_writing, title_memory_allocated, title_memory_freed, title_memory_placeholder, title_memory_reading,
    title_memory_remapped,
    title_memory_remapping, title_memory_remapping_in, title_memory_splitting, title_memory_unmapping, title_memory_written,
    title_memory_kept,
    writing as kernel_will_write,
};
#[cfg(windows)]
pub use watch::{SoftViews, soft_view_guards, title_memory_making_real, use_soft_views};
