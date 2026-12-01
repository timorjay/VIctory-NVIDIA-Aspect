//! Mesh draws launched by the card (`VICTORY_MESH_LAUNCH=1`; off by
//! default; read once, as the translations of mesh shaders differ with it).
//!
//! The title draws its meshes one indirect record a call, each from a slot
//! of an argument buffer its own compute passes wrote (some 3,500 mesh
//! draws in a frame of gameplay, `crate::draw`'s `batches`). Each record
//! is bounded before the card reads it (`crate::indirect`): a pass of ours
//! between two waits for every earlier shader write, for each record alone
//! or, with the batches, for the records between two points where
//! arguments may change. With the switch the record is read by the draw
//! itself: the mesh pipeline has an amplification stage of ours in front
//! of the translated mesh shader (`victory_shader::emit::launch_stage`),
//! which loads the record's three words where the title wrote them, bounds
//! them as the clamp bounds a mesh record, charges the list's budget as
//! the clamp does, and launches the mesh groups. No pass of ours runs
//! between the draws, and no wait of ours, but the one described below. A
//! mesh dispatch whose count the CPU knows (the title's `DispatchMesh`)
//! gives the count as a root constant and is launched the same way,
//! unbounded by the budget as before.
//!
//! What orders the title's passes before the draws that read their
//! records is the title's own wait (its barriers and pipeline syncs, each
//! a wait for every shader write here), as on the console. Where the
//! clamp's batches would have waited for us (a dispatch, a draw that
//! stores to buffers or a copy since the title's last wait, or the first
//! launch of a host list), one wait for every earlier shader write goes
//! before the draw instead, so the record is read after everything
//! recorded before it, as the clamp read it (`VICTORY_INDIRECT_BATCH=2`'s
//! reading, that a dispatch's writes count only after the title waits for
//! them, applies here too).
//!
//! One change: the draws' amplification groups may run in another order
//! than the list's (nothing orders draws now), so when a list's budget
//! runs out, which of its records run empty is the card's order and no
//! longer the list's. The bound on the list's total work, the guard
//! against a list that runs for seconds, is the same. (The title asks for
//! some 30,000 mesh groups a frame, 4 million of a list's 2^30 budget.)
//!
//! An indirect call of up to 64 records without a count buffer is launched
//! record by record; one with a count buffer (or more records) keeps the
//! clamp and runs on the same pipeline made without the stage
//! (`HostPipeline::launch`'s `plain`, whose mesh shader declares the
//! payload with no stage in front of it: taken by Kelvaroq's RTX 5080
//! driver, not checked on others): the title makes no such call. A pipeline whose root signature or stream the host
//! refuses with the stage is made without it, and its records are clamped
//! as before.
//!
//! From stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0041
//! (`mesh-launch-wide-hash`, `launch.rs`, `launch.hlsl`), there on by
//! default. Its numbers (RTX 5080, 4K): an indirect mesh draw cost about 14
//! us of the card against about 4 us with a count the CPU knows, 58 to 94
//! ms of the card a frame; with 0041 and 0042 a frame of 198.3 ms took
//! 119.8 and the card was busy 35 % of it instead of 78 %; 3,200 draws in a
//! synthetic list 30.54 ms before, 0.64 after. This tree clamps the records
//! in batches already (`VICTORY_INDIRECT_BATCH`), so the gain here is
//! smaller. Here the stage is written by the translator's own DXIL writer
//! (Kelvaroq embeds DXC's output) and bounds as this tree's clamp does: a
//! record of more than 65,535 groups is a slot the title has not filled and
//! runs empty (Kelvaroq's clamps it to 65,535), the budget is 2^30
//! (Kelvaroq's 2^27), and `VICTORY_INDIRECT_REST` is kept.
//!
//! Not run in the title. To check there: the mesh draws' picture against a
//! run without the switch (captures), the frame line's records launched,
//! and the card's time per frame (`card_clock_line`); the budget's notes
//! (records refused) should stay where they were.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// Whether mesh pipelines get the stage and their records are launched by
/// it: the translator's switch, read once.
pub(crate) fn on() -> bool {
    victory_shader::emit::mesh_launch()
}

/// The stage's code, made once (`VICTORY_INDIRECT_REST` as the clamp reads
/// it, also once).
pub(crate) fn bytes() -> &'static [u8] {
    static CODE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    CODE.get_or_init(|| {
        let rest = std::env::var("VICTORY_INDIRECT_REST").map_or(true, |v| v != "0");
        victory_shader::emit::launch_stage(rest)
    })
}

/// [`bytes`] as a pipeline's amplification stage.
pub(crate) fn code() -> D3D12_SHADER_BYTECODE {
    let code = bytes();
    D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() }
}

/// The three root parameters the stage reads, in order: the direct group
/// count (one constant), the record (a root SRV), the list's budget (a
/// root UAV). Five root words.
pub(crate) fn params() -> [D3D12_ROOT_PARAMETER1; 3] {
    let space = victory_shader::emit::LAUNCH_SPACE;
    let descriptor = |kind| D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: 0,
                RegisterSpace: space,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_AMPLIFICATION,
    };
    [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: space, Num32BitValues: 1 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_AMPLIFICATION,
        },
        descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV),
        descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV),
    ]
}

/// What one launch reads.
#[derive(Clone, Copy)]
pub(crate) enum Launch {
    /// The record at this address on the card.
    Record(u64),
    /// A group count known on the CPU.
    Direct(u32),
}

/// Since the last frame-rate line: records read by the card, dispatches
/// whose count the CPU gave, waits of ours before a launch, calls on the
/// pipeline without the stage, records that found no budget to charge.
static LAUNCHED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Our wait for every earlier shader write, before a launch where the
/// clamp's batch would have been opened anew (`crate::draw`). Diagnostics:
/// `VICTORY_BARRIER_TEST=indirect` leaves it out, as it does the clamp's.
pub(crate) fn wait(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    if crate::copystat::barrier_test() & 2 != 0 {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::barrier_census::add(crate::barrier_census::C::LaunchWaits, 1);
    LAUNCHED[2].fetch_add(1, Ordering::Relaxed);
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    // SAFETY: an open list.
    unsafe { list.list.ResourceBarrier(&[barrier]) };
}

/// A call went to the pipeline without the stage.
pub(crate) fn plain() {
    LAUNCHED[3].fetch_add(1, Ordering::Relaxed);
}

/// Records the launch of one mesh draw: the mesh pipeline with its stage
/// is bound, with the stage's parameters at `roots`; `what` is the
/// record's address on the card (the card reads it) or the group count the
/// CPU knows. False, with nothing recorded, if the list has no budget for
/// a record or is no mesh list.
pub(crate) fn record(list: &HostList, roots: [u32; 3], what: Launch) -> bool {
    let Ok(l6) = windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&list.list) else {
        return false;
    };
    let (direct, record, budget) = match what {
        Launch::Record(address) => {
            let Some(budget) = list.budget() else {
                LAUNCHED[4].fetch_add(1, Ordering::Relaxed);
                return false;
            };
            (victory_shader::emit::LAUNCH_RECORD, address, budget)
        }
        // The stage reads neither the record nor the budget then; the
        // root views are set all the same (to nothing).
        Launch::Direct(x) => (x.min(65_535), 0, 0),
    };
    // SAFETY: an open list with the mesh pipeline and its root signature
    // set; the record's copy and the budget are live buffers the list
    // holds.
    unsafe {
        list.list.SetGraphicsRoot32BitConstant(roots[0], direct, 0);
        list.list.SetGraphicsRootShaderResourceView(roots[1], record);
        list.list.SetGraphicsRootUnorderedAccessView(roots[2], budget);
        l6.DispatchMesh(1, 1, 1);
    }
    LAUNCHED[usize::from(matches!(what, Launch::Direct(_)))].fetch_add(1, Ordering::Relaxed);
    true
}

/// For the frame-rate line (`split_line`), with the switch on.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [records, direct, waits, plain, broke] = std::array::from_fn(|i| LAUNCHED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if !on() {
        return;
    }
    tracing::info!(
        "mesh draws launched by the card per frame (VICTORY_MESH_LAUNCH): {records:.0} records read where the title wrote them, \
         {direct:.0} counts known on the CPU, {waits:.1} waits of ours before one, {plain:.1} calls on pipelines without the stage, \
         {broke:.1} records dropped for want of a budget"
    );
}
