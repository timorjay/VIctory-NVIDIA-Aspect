//! What the host device and Windows offer, logged once when the host device
//! is made (list item N1).
//!
//! Several switches quietly fall back when a feature is missing: GPU upload
//! heaps (`VICTORY_SEND_BAR`, `VICTORY_WINDOWS_BAR_MB`, the card keep-awake's
//! mapped buffer) need Windows 11's WDDM 3.x on top of the Agility SDK, and
//! ideas on the research list (one `ExecuteCommandLists` with enhanced
//! barriers, title memory opened as a heap) depend on others. One line says
//! which are there, so a result can be read with them in mind, and whether
//! Windows schedules the GPU in hardware: without it each fence wait costs
//! the CPU more (NVIDIA's synchronization notes give about 0.2 ms).

use windows::Win32::Graphics::Direct3D12::*;

/// Fills `data` with feature `feature`; false when the runtime does not know
/// the query (an older runtime) or the call fails.
fn query<T: Default>(device: &ID3D12Device, feature: D3D12_FEATURE) -> Option<T> {
    let mut data = T::default();
    // SAFETY: writes `data`, of the size given, for the feature named.
    let ok = unsafe { device.CheckFeatureSupport(feature, (&raw mut data).cast(), size_of::<T>() as u32) }.is_ok();
    ok.then_some(data)
}

/// Windows' hardware GPU scheduling: `HwSchMode` 2 on, 1 off; missing means
/// Windows' default (off on Windows 10, on for new installs of Windows 11
/// with a driver that offers it). Only read, never changed.
fn hardware_scheduling() -> &'static str {
    match crate::tdr::dword("HwSchMode") {
        Some(2) => "on",
        Some(1) => "off",
        Some(_) => "unknown value",
        None => "default (not set)",
    }
}

/// Logs the census (`host capabilities`).
pub(crate) fn log(device: &ID3D12Device) {
    let o = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS>(device, D3D12_FEATURE_D3D12_OPTIONS);
    let o5 = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>(device, D3D12_FEATURE_D3D12_OPTIONS5);
    let o12 = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>(device, D3D12_FEATURE_D3D12_OPTIONS12);
    let o16 = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device, D3D12_FEATURE_D3D12_OPTIONS16);
    let o17 = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS17>(device, D3D12_FEATURE_D3D12_OPTIONS17);
    let o20 = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS20>(device, D3D12_FEATURE_D3D12_OPTIONS20);
    let heaps = query::<D3D12_FEATURE_DATA_EXISTING_HEAPS>(device, D3D12_FEATURE_EXISTING_HEAPS);
    let arch = query::<D3D12_FEATURE_DATA_ARCHITECTURE1>(device, D3D12_FEATURE_ARCHITECTURE1);
    let yes = |b: Option<bool>| match b {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    tracing::info!(
        resource_binding_tier = o.map_or(-1, |o| o.ResourceBindingTier.0),
        resource_heap_tier = o.map_or(-1, |o| o.ResourceHeapTier.0),
        raytracing_tier = o5.map_or(-1, |o| o.RaytracingTier.0),
        enhanced_barriers = yes(o12.map(|o| o.EnhancedBarriersSupported.as_bool())),
        relaxed_format_casting = yes(o12.map(|o| o.RelaxedFormatCastingSupported.as_bool())),
        gpu_upload_heaps = yes(o16.map(|o| o.GPUUploadHeapSupported.as_bool())),
        manual_write_tracking = yes(o17.map(|o| o.ManualWriteTrackingResourceSupported.as_bool())),
        compute_only_write_watch = yes(o20.map(|o| o.ComputeOnlyWriteWatchSupported.as_bool())),
        recreate_at_tier = o20.map_or(-1, |o| o.RecreateAtTier.0),
        existing_heaps = yes(heaps.map(|h| h.Supported.as_bool())),
        uma = yes(arch.map(|a| a.UMA.as_bool())),
        hardware_scheduling = hardware_scheduling(),
        "host capabilities"
    );
}
