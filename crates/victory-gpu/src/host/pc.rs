//! What the PC has: settings picked from its video memory, memory and cores
//! (`VICTORY_SIZE_FROM_PC`), and the high-performance card of a PC with two
//! (`VICTORY_ADAPTER_PREFER_HIGH`).
//!
//! After stellarr-studio/kelvaroq (GPL-3.0-or-later), whose launcher reads the
//! PC (`src/hardware.rs`) and sets some of the engine's variables by its size
//! (`src/launcher/Hardware.cs`, `ProfileRule`). Here they are code behind a
//! switch: what a variable or another switch sets is never changed.

use super::*;

/// Kelvaroq's three sizes of PC, by the card's own memory and the PC's memory
/// (in GiB, rounded to the nearest): under 10 or under 16 is small, at least 10
/// and 16 medium, at least 16 and 32 large.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Size {
    Small,
    Medium,
    Large,
}

/// Bytes in GiB, rounded to the nearest (Kelvaroq's `Hardware.GiB`: a card
/// of 15.9 GiB counts as 16).
fn gib(bytes: u64) -> u64 {
    (bytes + (1 << 29)) >> 30
}

/// The size of a PC whose card has `vram` bytes of its own and whose memory
/// is `ram` bytes; `None` for a card that shares the PC's memory (`uma` not
/// known counts so too) or memory not known: no setting is picked there.
pub(crate) fn size_of_pc(vram: u64, ram: Option<u64>, uma: Option<bool>) -> Option<Size> {
    if uma != Some(false) || vram == 0 {
        return None;
    }
    let (video, system) = (gib(vram), gib(ram?));
    Some(if video >= 16 && system >= 32 {
        Size::Large
    } else if video >= 10 && system >= 16 {
        Size::Medium
    } else {
        Size::Small
    })
}

impl Size {
    /// The most bytes of copies of title buffers in the card's memory, in MiB
    /// (`VICTORY_CARD_BUFFERS_MB`): 256, 512, 1,024. Kelvaroq: writable copies
    /// can need a second copy (here their "before" twins), so a small PC keeps
    /// less, and none keeps more than its engine's public 1 GiB.
    fn card_buffers_mb(self) -> u64 {
        match self {
            Size::Small => 256,
            Size::Medium => 512,
            Size::Large => 1024,
        }
    }
}

/// Kelvaroq's helper count: half the physical cores, 1 to 12 (copy and
/// compare workers share cores with the title and the submitting thread);
/// `None` where the cores are not known.
pub(crate) fn threads_of_cores(physical: Option<usize>) -> Option<usize> {
    physical.filter(|&n| n > 0).map(|n| (n / 2).clamp(1, 12))
}

/// Whether settings still unset are picked from the PC
/// (`VICTORY_SIZE_FROM_PC=1`; off by default). Read once: what it sets is
/// chosen once, before the first copy goes to the card and before the
/// helpers are made.
///
/// What it picks, where neither its variable nor a switch that sizes it says:
/// - the card's room for title buffers ([`Size::card_buffers_mb`]), not with
///   `VICTORY_CARD_BUFFERS_MB` or `VICTORY_CARD_ROOM_AUTO`. On a large PC this
///   is less than the 2,048 MiB this tree gives 16 GB cards by default;
/// - the helpers of `shadow::wide` ([`threads_of_cores`]), not with
///   `VICTORY_WIDE_THREADS`.
///
/// Not ported: Kelvaroq's texture staging a frame (`VICTORY_TEXTURE_STAGE_MB`
/// 64, 128 and 192 MiB) is at or below this tree's 96 to 384 MiB at every
/// size, so it could only delay textures; and its copy-queue landing buffers
/// (`VICTORY_QUEUE2_LANDING_MB`) have no counterpart in this tree.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SIZE_FROM_PC"))
}

/// The PC's memory in bytes (`GlobalMemoryStatusEx`'s total).
fn ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}

/// The PC's physical cores: one `RelationProcessorCore` record each,
/// whatever its SMT twins (as Kelvaroq counts them, and `victory-hle`'s
/// DirectStorage workers).
fn physical_cores() -> Option<usize> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut len: u32 = 0;
    // SAFETY: a null buffer asks for the size.
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: the buffer is `len` bytes and the call writes at most that.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>(),
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    records(&buf[..(len as usize).min(buf.len())])
}

/// How many records `buf` holds, each with its length at bytes 4..8.
fn records(buf: &[u8]) -> Option<usize> {
    let (mut at, mut n) = (0usize, 0usize);
    while at + 8 <= buf.len() {
        let size = u32::from_ne_bytes(buf[at + 4..at + 8].try_into().ok()?) as usize;
        if size < 8 || at + size > buf.len() {
            break;
        }
        n += 1;
        at += size;
    }
    (n > 0).then_some(n)
}

/// The host card's own memory in bytes and whether it shares the PC's
/// (`None`: not known).
fn card(host: &Host) -> (u64, Option<bool>) {
    let vram = host
        .adapter
        .as_ref()
        // SAFETY: a plain query.
        .and_then(|a| unsafe { a.GetDesc1() }.ok())
        .map_or(0, |d| d.DedicatedVideoMemory as u64);
    let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
    // SAFETY: the feature, structure and size agree.
    let uma = unsafe {
        host.device
            .CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE1, (&raw mut arch).cast(), size_of_val(&arch) as u32)
    }
    .ok()
    .map(|()| arch.UMA.as_bool());
    (vram, uma)
}

/// [`on`]'s room for copies of title buffers in MiB, where
/// `VICTORY_CARD_BUFFERS_MB` and `VICTORY_CARD_ROOM_AUTO` leave it to the
/// default (the caller asks only then); `None` when off or the PC's size is
/// not known. Logged.
pub(crate) fn card_buffers_mb() -> Option<u64> {
    if !on() {
        return None;
    }
    let host = crate::host::host()?;
    let (vram, uma) = card(host);
    let ram = ram();
    let size = size_of_pc(vram, ram, uma);
    let mb = size.map(Size::card_buffers_mb);
    tracing::info!(
        "settings from the PC (VICTORY_SIZE_FROM_PC): title buffers' card room {} (a {} PC: the card's own memory {} MB{}, the PC's {} MB)",
        mb.map_or("left to the default".into(), |mb| format!("{mb} MB")),
        size.map_or("not sized", |s| match s {
            Size::Small => "small",
            Size::Medium => "medium",
            Size::Large => "large",
        }),
        vram >> 20,
        match uma {
            Some(false) => "",
            Some(true) => ", shared with the PC's",
            None => ", shared with the PC's or not: not known",
        },
        ram.map_or("not known".into(), |r| (r >> 20).to_string()),
    );
    mb
}

/// [`on`]'s helper count, where `VICTORY_WIDE_THREADS` is unset (the caller
/// asks only then); `None` when off or the cores are not known. Logged.
pub(crate) fn wide_threads() -> Option<usize> {
    if !on() {
        return None;
    }
    let physical = physical_cores();
    let n = threads_of_cores(physical);
    tracing::info!(
        "settings from the PC (VICTORY_SIZE_FROM_PC): {} helpers for refreshes on several threads (half of {} physical cores, 1 to 12)",
        n.map_or("the default number of".into(), |n| n.to_string()),
        physical.map_or("an unknown number of".into(), |p| p.to_string()),
    );
    n
}

/// Whether the host device goes on the card DXGI ranks first for high
/// performance, where `VICTORY_ADAPTER` names none
/// (`VICTORY_ADAPTER_PREFER_HIGH=1`; off by default). Read once: the device is
/// made once.
///
/// On a laptop with two cards Windows' default card can be the one in the
/// processor: Kelvaroq issue #29 (stellarr-studio/kelvaroq), where the title
/// ran at about a frame a second until its launcher picked the NVIDIA card
/// with `IDXGIFactory6::EnumAdapterByGpuPreference(HIGH_PERFORMANCE)`
/// (`src/adapters.rs`, after XCL 2dd04da). It could become the default after
/// a check on a desktop with two cards (where Windows' default may be the one
/// the display is on, and the per-app choice in Windows' graphics settings
/// wins over this order).
fn prefer_high() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_ADAPTER_PREFER_HIGH"))
}

/// The name in an adapter's description.
fn name_of(desc: &DXGI_ADAPTER_DESC1) -> String {
    let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    String::from_utf16_lossy(&desc.Description[..len])
}

/// [`prefer_high`]'s card: the first hardware one in DXGI's high-performance
/// order; `None` when off, or when DXGI gives none (Windows' default card is
/// used then, as without the switch). Logged with Windows' default card.
pub(super) fn high_performance_adapter() -> Option<IDXGIAdapter1> {
    if !prefer_high() {
        return None;
    }
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory = match CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "VICTORY_ADAPTER_PREFER_HIGH: no DXGI 1.6 factory; Windows' default card is used");
                return None;
            }
        };
        let default = factory.EnumAdapters1(0).ok().and_then(|a| a.GetDesc1().ok()).map(|d| name_of(&d));
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            tracing::warn!(
                adapter = %name_of(&desc),
                memory_mb = desc.DedicatedVideoMemory / (1024 * 1024),
                windows_default = default.as_deref().unwrap_or("not known"),
                "host device on the high-performance card (VICTORY_ADAPTER_PREFER_HIGH)"
            );
            return Some(adapter);
        }
        tracing::warn!("VICTORY_ADAPTER_PREFER_HIGH: DXGI ranks no hardware card; Windows' default card is used");
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kelvaroq's sizes, with its rounding and its refusals.
    #[test]
    fn a_pc_is_sized_by_its_cards_memory_and_its_own() {
        const G: u64 = 1 << 30;
        let sized = |vram: u64, ram: u64| size_of_pc(vram, Some(ram), Some(false));
        assert_eq!(sized(8 * G, 32 * G), Some(Size::Small));
        assert_eq!(sized(12 * G, 8 * G), Some(Size::Small));
        assert_eq!(sized(12 * G, 16 * G), Some(Size::Medium));
        assert_eq!(sized(16 * G, 16 * G), Some(Size::Medium));
        assert_eq!(sized(16 * G, 32 * G), Some(Size::Large));
        // Rounded to the nearest GiB: 15.6 GiB of card and 31.8 of memory are 16 and 32.
        assert_eq!(sized(16 * G - 400 * (1 << 20), 32 * G - 200 * (1 << 20)), Some(Size::Large));
        assert_eq!(sized(10 * G - 600 * (1 << 20), 16 * G), Some(Size::Small));
        assert_eq!(size_of_pc(16 * G, Some(32 * G), Some(true)), None, "a card in the processor");
        assert_eq!(size_of_pc(16 * G, Some(32 * G), None), None);
        assert_eq!(size_of_pc(16 * G, None, Some(false)), None);
        assert_eq!(size_of_pc(0, Some(32 * G), Some(false)), None);
        assert_eq!(Size::Small.card_buffers_mb(), 256);
        assert_eq!(Size::Large.card_buffers_mb(), 1024);
    }

    #[test]
    fn helpers_are_half_the_physical_cores() {
        assert_eq!(threads_of_cores(Some(1)), Some(1));
        assert_eq!(threads_of_cores(Some(8)), Some(4));
        assert_eq!(threads_of_cores(Some(16)), Some(8));
        assert_eq!(threads_of_cores(Some(64)), Some(12));
        assert_eq!(threads_of_cores(Some(0)), None);
        assert_eq!(threads_of_cores(None), None);
    }

    #[test]
    fn core_records_are_counted_by_their_lengths() {
        let mut buf = Vec::new();
        for size in [48u32, 80, 48] {
            let mut r = vec![0u8; size as usize];
            r[4..8].copy_from_slice(&size.to_ne_bytes());
            buf.extend(r);
        }
        assert_eq!(records(&buf), Some(3));
        assert_eq!(records(&buf[..buf.len() - 1]), Some(2), "a cut record is not counted");
        assert_eq!(records(&[0; 8]), None);
        // The live machine has some.
        assert!(physical_cores().is_some_and(|n| n >= 1));
    }
}
