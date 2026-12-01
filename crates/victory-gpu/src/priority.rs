//! Residency priorities (`VICTORY_RESIDENCY_PRIORITY=1`; off by default;
//! read once): what the host renders to and writes, and the card copies of
//! title buffers, are made high priority, so that when the card's memory
//! passes the budget Windows moves textures the title fills into the PC's
//! memory before them.
//!
//! Everything of ours had the default, normal priority. Past the budget the
//! video memory manager moves memory of the lowest priority into the PC's
//! memory first, and among equals what was used least lately; the card then
//! reads it over the bus (an RTX 5070 on PCIe 4.0 x16: some 25 GB/s against
//! 670 on the card). A render target or a buffer shaders write is read and
//! written several times a frame, a texture sampled a few times; a texture
//! in the PC's memory costs its draws, a target there costs every pass. The
//! player's hour of 1 Dec stood within 2 % of the budget for most of it
//! (10.1 to 10.86 GB of 10.99), with 2.2 to 2.5 GB of render targets and
//! some 1,030 MB of card copies of title buffers: these are what this
//! raises. `ID3D12Device1::SetResidencyPriority` is the hint the system
//! takes for this: which objects to keep in the card's memory when it must
//! move some out. (Not measured over the budget yet: compare a run that
//! passes it with and without, by the frame times after it passes.)
//!
//! The textures the title fills stay normal: their blocks are the most of
//! what the card holds, and they are what the sweep lets go of first.
//! Each call is counted for the memory line ([`HIGH`]).

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Whether the switch is on (read once).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_RESIDENCY_PRIORITY");
        if on {
            tracing::info!(
                "render targets, depth textures, their twins and card copies of title buffers made high residency \
                 priority (VICTORY_RESIDENCY_PRIORITY)"
            );
        }
        on
    })
}

/// Since the start: objects made high priority, their bytes, and calls the
/// device refused.
pub(crate) static HIGH: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Makes `resource`, new, of `device`, high priority, with the switch on.
pub(crate) fn high(device: &ID3D12Device, resource: &ID3D12Resource) {
    if !on() {
        return;
    }
    if set(device, resource, D3D12_RESIDENCY_PRIORITY_HIGH).is_err() {
        HIGH[2].fetch_add(1, Ordering::Relaxed);
        return;
    }
    // SAFETY: plain queries of a live resource and its device.
    let bytes = unsafe {
        let desc = resource.GetDesc();
        device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes
    };
    HIGH[0].fetch_add(1, Ordering::Relaxed);
    if bytes != u64::MAX {
        HIGH[1].fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Gives `resource` of `device` priority `priority`.
fn set(
    device: &ID3D12Device,
    resource: &ID3D12Resource,
    priority: D3D12_RESIDENCY_PRIORITY,
) -> windows::core::Result<()> {
    let device1: ID3D12Device1 = device.cast()?;
    let objects = [Some(resource.cast::<ID3D12Pageable>()?)];
    let priorities = [priority];
    // SAFETY: one live object and one priority, as the count says.
    unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) }
}
