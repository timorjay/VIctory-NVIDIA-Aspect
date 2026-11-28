//! Title textures detiled on the card (`VICTORY_CARD_DETILE=1`; off unless
//! set; also by `VICTORY_AB`).
//!
//! Without it a changed title texture is read whole, detiled on the PC
//! into its staging buffer (`Staging::detile`, the address arithmetic of
//! `victory_formats::texture::Layout::detile`, element run by element run,
//! into write-combined upload memory), and copied into the texture. With
//! it the staging buffer gets the texture's bytes as the title laid them
//! out (one plain copy), and the list that uploads the texture, at the
//! place its copies are recorded, runs a compute shader that writes the
//! texels into a buffer of the card's laid out as the host texture's
//! subresources; the copies read that buffer instead of the staging
//! buffer. The shader and its arithmetic are
//! `victory_formats::texture::card`, whose tests hold it to the PC's
//! detiling byte for byte (a Rust copy of the shader's `main`, for every
//! mode, element size and level the PC's detiler covers).
//!
//! What the PC still does per texture: the write watch, reading and
//! hashing the memory (change detection is as it was), and the plain copy
//! (the same bytes into the same upload memory: it saves the arithmetic,
//! not the writing). Covered: linear and every mode without pipe or bank
//! XOR (`S`, `D`, 256 B, 4 KiB and 64 KiB blocks, thin and thick, mip
//! tails, arrays, block compression), up to 2 GiB; that is every texture
//! the PC detiles at all (XOR and MSAA contents are not uploaded). Not
//! covered and detiled on the PC as before: levels on demand
//! (`crate::tiles`, whose staging buffer holds zeros for the levels that
//! are not the title's), and any layout the shader's part refuses (counted
//! by reason in [`line`]).
//!
//! The switch is asked when a texture's staging buffer is made: one made
//! the other way is made again at its next upload (and detiled whole once
//! then), so `VICTORY_AB` can flip it while the title runs.
//!
//! The shader replaces the list's compute root signature and pipeline
//! (`HostList::card_state`): the draw being bound is bound again
//! (`crate::draw`).
//!
//! The design is Xenia's (`texture_load_*.cs` over its card-side copy of
//! guest memory) and RPCS3's (`cs_deswizzle_3d`); fxceless/victory-fork
//! 3461f52faa (`gpudetile.rs`) and kylepelham/El1xr
//! (`texture/gpu_detile.rs`, `VICTORY_GPU_DETILE`) did it in a list's
//! prelude, with the pattern tables in the staging buffer. Nobody published
//! a CPU time it saved; the PC's detile ran at 0.07 ms a MB on the user's
//! PC (`digest`'s note) and 10.8-14.3 GB/s on a 2.3 GHz Xeon
//! (docs/cpu-research/08).
//!
//! Picture: the same bytes into the same texels if the arithmetic is
//! right, which the tests check on the PC only. To check in the title:
//! captures of the same scene with the switch off and on, and
//! `VICTORY_REFRESH_CHECK=1`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use victory_formats::texture::Layout;
use victory_formats::texture::card::{self as shader, Part};
use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// The switch, asked when a staging buffer is made.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_CARD_DETILE")
}

/// The shader's root signature and pipeline.
struct Detiler {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: immutable D3D12 objects, which are free-threaded.
unsafe impl Send for Detiler {}
// SAFETY: as above.
unsafe impl Sync for Detiler {}

/// Compiles the shader (`cs_5_1`, the root signature inside it), as the
/// card compare is (`Host::make_card_work`).
fn make(device: &ID3D12Device) -> windows::core::Result<Detiler> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out
    // pointers are ours.
    let compiled = unsafe {
        D3DCompile(
            shader::SHADER.as_ptr().cast(),
            shader::SHADER.len(),
            windows::core::s!("texture detile"),
            None,
            None,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
            tracing::warn!("the texture detile shader: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes; the root signature is inside the shader.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        crate::host::name(&pso, || "texture detile".into());
        Ok(Detiler { root, pso })
    }
}

/// The detiler, made at the first ask; `None` (said once) if the shader
/// could not be made: textures are detiled on the PC then.
fn detiler() -> Option<&'static Detiler> {
    static MADE: OnceLock<Option<Detiler>> = OnceLock::new();
    MADE.get_or_init(|| {
        let host = crate::host::host()?;
        match make(&host.device) {
            Ok(d) => {
                tracing::info!("title textures are detiled on the card (VICTORY_CARD_DETILE)");
                Some(d)
            }
            Err(e) => {
                tracing::warn!(error = %e, "VICTORY_CARD_DETILE: the detile shader could not be made; textures are detiled on the PC");
                None
            }
        }
    })
    .as_ref()
}

/// A staging buffer's detiling on the card.
pub(crate) struct Card {
    /// The card's buffer the shader writes and the copies read, laid out
    /// as the staging buffer's footprints; in the common state between
    /// uploads.
    linear: ID3D12Resource,
    parts: Vec<Part>,
    /// The bytes the staging buffer takes: the tiled copy, padded with
    /// zeros to whole words.
    pub(crate) raw: u64,
}

/// Why a texture is detiled on the PC with the switch on ([`line`]).
#[derive(Clone, Copy)]
enum Fallback {
    /// The shader could not be made.
    NoShader = 0,
    /// Levels on demand.
    OnDemand = 1,
    /// A layout or footprint the shader's part refuses (XOR, MSAA, past
    /// 2 GiB, or one the PC's detiler refuses as well).
    Refused = 2,
    /// No buffer of the card's could be had.
    NoBuffer = 3,
}

fn fall_back(why: Fallback) -> Option<Card> {
    FALLBACKS[why as usize].fetch_add(1, Relaxed);
    None
}

/// With the switch on: the detiling on the card of a staging buffer of
/// `read` bytes of `layout`'s memory laid out as `footprints` (and `rows`,
/// `total` bytes), part `i` being (level, slice) `part(i)`; `None` (its
/// reason counted) for one detiled on the PC.
pub(crate) fn plan(
    layout: &Layout,
    read: usize,
    on_demand: bool,
    footprints: &[D3D12_PLACED_SUBRESOURCE_FOOTPRINT],
    rows: &[u32],
    part: impl Fn(usize) -> (u32, u32),
    total: u64,
) -> Option<Card> {
    if on_demand {
        return fall_back(Fallback::OnDemand);
    }
    if detiler().is_none() {
        return fall_back(Fallback::NoShader);
    }
    let mut parts = Vec::with_capacity(footprints.len());
    for (i, (footprint, &rows)) in footprints.iter().zip(rows).enumerate() {
        let (mip, slice) = part(i);
        let f = footprint.Footprint;
        let pitch = u64::from(f.RowPitch);
        // The bytes `Staging::detile` gives the part.
        let len = (pitch * u64::from(rows) * u64::from(f.Depth)).min(total.saturating_sub(footprint.Offset));
        match shader::part(layout, mip, slice, footprint.Offset, pitch, pitch * u64::from(rows), len, read as u64) {
            Ok(p) => parts.push(p),
            Err(_) => return fall_back(Fallback::Refused),
        }
    }
    let end = parts.iter().map(Part::end).max().unwrap_or(0).max(total);
    let Some(linear) = crate::host::host().and_then(|host| host.uav_buffer(end.next_multiple_of(256))) else {
        return fall_back(Fallback::NoBuffer);
    };
    crate::host::name(&linear, || format!("texture detiled on the card, {total} bytes"));
    STATS[MADE].fetch_add(1, Relaxed);
    Some(Card {
        linear,
        parts,
        raw: shader::raw_size(read as u64).next_multiple_of(16),
    })
}

/// `Staging::detile` on the card's way: the title's bytes as they lie, then
/// zeros to [`Card::raw`].
///
/// # Safety
/// `data` is the staging buffer's mapping, of `card.raw` bytes, that only
/// the caller writes now.
pub(crate) unsafe fn stage(card: &Card, data: *mut u8, tiled: &[u8]) {
    let started = std::time::Instant::now();
    let size = tiled.len().min(card.raw as usize);
    // SAFETY: inside the mapping, by the caller's word.
    unsafe {
        std::ptr::copy_nonoverlapping(tiled.as_ptr(), data, size);
        std::ptr::write_bytes(data.add(size), 0, card.raw as usize - size);
    }
    STATS[RAW_BYTES].fetch_add(size as u64, Relaxed);
    STATS[RAW_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
}

/// Records into `list`, where the texture's copies follow, the detiling of
/// the staging buffer (`staging` from byte `base`) into the card's buffer,
/// which is left in the copy source state for those copies ([`copied`]
/// brings it back). Replaces the list's compute root signature and
/// pipeline, and tells the list so. False if nothing was recorded (no
/// shader): the copies must not be recorded then.
pub(crate) fn record(list: &HostList, staging: &ID3D12Resource, base: u64, card: &Card) -> bool {
    let Some(d) = detiler() else {
        return false;
    };
    use crate::host::transition;
    list.keep(&card.linear);
    let l = &list.list;
    // SAFETY: an open list; live buffers the list keeps until it has run;
    // the detiler's own root signature, no descriptor tables.
    unsafe {
        l.ResourceBarrier(&[transition(&card.linear, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        l.SetComputeRootSignature(&d.root);
        l.SetPipelineState(&d.pso);
        l.SetComputeRootShaderResourceView(1, staging.GetGPUVirtualAddress() + base);
        l.SetComputeRootUnorderedAccessView(2, card.linear.GetGPUVirtualAddress());
        for part in &card.parts {
            l.SetComputeRoot32BitConstants(0, shader::C::COUNT as u32, part.constants.as_ptr().cast(), 0);
            l.Dispatch(part.groups[0], part.groups[1], part.groups[2]);
        }
        l.ResourceBarrier(&[transition(&card.linear, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
    }
    list.card_state.store(true, Relaxed);
    STATS[TEXTURES].fetch_add(1, Relaxed);
    STATS[DISPATCHES].fetch_add(card.parts.len() as u64, Relaxed);
    true
}

/// After the copies from the card's buffer: back to the common state, which
/// the next detiling starts from.
pub(crate) fn copied(list: &HostList, card: &Card) {
    // SAFETY: an open list and a live buffer the list keeps.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            &card.linear,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )])
    };
}

/// The buffer the copies read (the footprints' offsets count from its
/// start).
pub(crate) fn source(card: &Card) -> &ID3D12Resource {
    &card.linear
}

/// With the switch on: `Staging::detile` on the PC took `ns`.
pub(crate) fn detiled_on_pc(ns: u64) {
    STATS[PC_TEXTURES].fetch_add(1, Relaxed);
    STATS[PC_NS].fetch_add(ns, Relaxed);
}

const TEXTURES: usize = 0;
const DISPATCHES: usize = 1;
const RAW_BYTES: usize = 2;
const RAW_NS: usize = 3;
const MADE: usize = 4;
const PC_TEXTURES: usize = 5;
const PC_NS: usize = 6;
/// Since the last line: uploads detiled on the card and their dispatches,
/// the bytes the PC copied as laid out for them and the time that took,
/// staging buffers made for the card's way; with the switch on, textures
/// detiled on the PC and the time that took.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// Since the last line: staging buffers made for the PC's way with the
/// switch on, by [`Fallback`].
static FALLBACKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The counts per frame, beside the frame-rate line, while anything was
/// counted (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let s = STATS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let f = FALLBACKS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    if s.iter().chain(&f).all(|&v| v == 0.0) {
        return;
    }
    tracing::info!(
        "textures detiled on the card per frame (VICTORY_CARD_DETILE): {:.1} uploads in {:.0} dispatches, the PC copying {:.2} MB \
         as laid out in {:.2} ms, {:.2} staging buffers made for it; on the PC {:.1} textures in {:.2} ms; staging buffers made \
         for the PC's way: {:.2} without the shader, {:.2} levels on demand, {:.2} refused by the shader's part, {:.2} without a \
         buffer of the card's",
        s[TEXTURES],
        s[DISPATCHES],
        s[RAW_BYTES] / 1e6,
        s[RAW_NS] / 1e6,
        s[MADE],
        s[PC_TEXTURES],
        s[PC_NS] / 1e6,
        f[Fallback::NoShader as usize],
        f[Fallback::OnDemand as usize],
        f[Fallback::Refused as usize],
        f[Fallback::NoBuffer as usize],
    );
}
