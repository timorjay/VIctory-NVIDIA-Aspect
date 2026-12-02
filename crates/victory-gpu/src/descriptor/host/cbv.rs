//! The title's constant buffer views as raw buffer views
//! (`VICTORY_CBV_IN_PLACE`, [`victory_shader::emit::cbv_in_place`]; off by
//! default; docs/bindless-cbv.md).
//!
//! The host wants a constant buffer view on 256 bytes and the console places
//! them on 16, so a table holding one was made afresh for every draw, its
//! constants copied at submission. With the switch on, translated programs
//! read every constant buffer they reach through the view heap as raw bytes,
//! and a slot whose record is a constant buffer view is made here as a raw
//! buffer view (`R32_TYPELESS`, `D3D12_BUFFER_SRV_FLAG_RAW`) of the same
//! bytes: a raw view needs its offset on 16 bytes only. A title slot shows the
//! host copy of the title's memory (its constants brought up to date by the
//! draws that read it, as a buffer view's are: [`copy`]); a dynamic slot
//! shows the memory its caller gives ([`HostHeap::raw_constant_at`]). A raw
//! twin is the same view.

use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{HostHeap, Kept, view_home};
use crate::host::host;
use crate::shadow::Shadow;

/// Whether constant buffer views are raw views ([`victory_shader::emit::cbv_in_place`]).
/// Said once in the log when on.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = victory_shader::emit::cbv_in_place();
        if on {
            tracing::info!(
                "VICTORY_CBV_IN_PLACE: constant buffer views are raw views of their bytes, programs read them as raw bytes, \
                 and tables that hold them stay in place"
            );
        }
        on
    })
}

/// The most a view shows: what a constant buffer view showed
/// (`super::constant_bytes`), the 64 KiB a program can index.
const LARGEST: u32 = 64 << 10;

/// The bytes a raw view of a constant buffer view of `size` bytes shows:
/// whole rows of 16 bytes (what a program reads at once), at most
/// [`LARGEST`]. Past them it reads zeros, as the console's loads past a
/// view's records do.
pub(crate) fn shown_bytes(size: u32) -> u64 {
    u64::from(size.min(LARGEST).next_multiple_of(16))
}

/// The raw view of `bytes` from byte `offset` of a buffer of `width` bytes, as
/// (first element, elements) of four bytes: `None` where it cannot begin (off
/// 16 bytes, the host's rule for raw views, or at or past the end) or shows
/// nothing. It ends at the buffer's end.
pub(crate) fn raw_window(offset: u64, bytes: u64, width: u64) -> Option<(u64, u32)> {
    if !offset.is_multiple_of(16) || offset >= width {
        return None;
    }
    let elements = bytes.min(width - offset) / 4;
    (elements > 0).then(|| (offset / 4, u32::try_from(elements).unwrap_or(u32::MAX)))
}

/// The description of the raw view [`raw_window`] gave.
pub(crate) fn raw_desc((first, elements): (u64, u32)) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: elements,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    }
}

/// The host copy a constant buffer view of `size` bytes at title `address` is
/// shown on, and the bytes it shows from `address` on: the copy of the title
/// buffer that holds them (made on first use), or a copy of their own bytes
/// where they do not begin on 16 bytes in it ([`view_home`], as a raw buffer
/// view's). Ends where the copy's title memory does.
fn home(address: u64, size: u32) -> Option<(Arc<Shadow>, u64)> {
    found_home(address, size).map(|(_, home, bytes)| (home, bytes))
}

/// [`home`], after the id ([`Shadow::id`]) of the copy `crate::shadow::find`
/// gave for the bytes: the two copies a view of them is made from, as a buffer
/// view's are (`super::srv_copies`).
fn found_home(address: u64, size: u32) -> Option<(u64, Arc<Shadow>, u64)> {
    let bytes = shown_bytes(size);
    if address == 0 || bytes == 0 {
        return None;
    }
    let shadow = crate::shadow::find(address, u64::from(size.min(LARGEST)))?;
    let bytes = bytes.min(shadow.left(address));
    if bytes == 0 {
        return None;
    }
    let found = shadow.id();
    Some((found, view_home(shadow, address, bytes, (0, true, 0)), bytes))
}

/// The ids of the copies a view of the constant buffer view of `size` bytes
/// at title `address` is made from now ([`make`] notes them as it makes one):
/// what `super::buffer_copies` says of a buffer view, for the stamp of such a
/// view kept ([`super::Stamp::Buffer`]).
pub(super) fn copies(address: u64, size: u32) -> Option<(u64, u64)> {
    let (found, home, _) = found_home(address, size)?;
    Some((found, home.id()))
}

/// For a draw that reads the constant buffer view of `size` bytes at title
/// `address` through a table kept in place, with the switch on: the host copy
/// its slot shows, the title address and the bytes to bring up to date there
/// when the list is submitted (`draw::readable`, as for a buffer view). The
/// same copy and bytes [`make`] made the view of: both ask [`home`].
pub(crate) fn copy(address: u64, size: u32) -> Option<(Arc<Shadow>, u64, u64)> {
    if !on() {
        return None;
    }
    let (shadow, bytes) = home(address, size)?;
    Some((shadow, address, bytes))
}

/// `super::make_twinned` for a constant buffer view of `size` bytes at title
/// `address`, with the switch on: the raw view of its bytes on their host copy
/// at `at`, and at `twin` (a raw twin is the same view); the copy's buffer,
/// which the slot holds. `None` (the slot is made a null raw view,
/// `super::null_for`): no copy, nothing to show, or no raw view there. The
/// ids of the two copies are noted in `super::MADE_ON`, as a buffer view's
/// make notes its own: the stamp of a view kept is read from there.
pub(super) fn make(
    address: u64,
    size: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let device = &host()?.device;
    let (found, shadow, bytes) = found_home(address, size)?;
    super::MADE_ON.set(Some((found, shadow.id())));
    let Some(window) = raw_window(shadow.offset(address), bytes, shadow.width()) else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                address = format_args!("{address:#x}"),
                size,
                "constant buffer view with no raw view on its host copy (VICTORY_CBV_IN_PLACE): read as zeros"
            );
        });
        return None;
    };
    let desc = raw_desc(window);
    // SAFETY: slots of our heaps; the range lies in the host copy's buffer.
    unsafe {
        device.CreateShaderResourceView(&shadow.buffer, Some(&desc), at);
        if let Some(twin) = twin {
            device.CreateShaderResourceView(&shadow.buffer, Some(&desc), twin);
        }
    }
    Some(Some(shadow.buffer.clone()))
}

impl HostHeap {
    /// [`HostHeap::constant_at`] with the switch on: slot `index` (a dynamic
    /// one, or a title slot a submission points at memory of its own) a raw
    /// view of the constants of `size` bytes at `gpu` of `buffer`, and its
    /// twin the same; the slot holds `buffer` if `holds`. The memory is what a
    /// constant buffer view of them showed (on 256 bytes, its 256-byte round
    /// inside `buffer`), and the raw view shows no more of it.
    pub(super) fn raw_constant_at(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32, holds: bool) {
        let Some(host) = host() else { return };
        // SAFETY: a live buffer that holds the range.
        let offset = gpu.wrapping_sub(unsafe { buffer.GetGPUVirtualAddress() });
        let Some(window) = raw_window(offset, shown_bytes(size), u64::MAX) else {
            return self.null_raw_at(index);
        };
        let desc = raw_desc(window);
        // SAFETY: a slot of our heap; the range lies in the buffer.
        unsafe { host.device.CreateShaderResourceView(buffer, Some(&desc), self.at(index)) };
        self.put(index);
        let twin = self.twin(index);
        if let Some(twin) = twin {
            // SAFETY: as above, and a slot of our heaps.
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&desc), twin) };
        }
        self.twin_made(index, twin.is_some());
        // After the descriptor: what it showed is let go when nothing shows
        // it any more.
        self.keep_ref(index, holds.then_some(buffer));
    }
}

#[cfg(test)]
mod tests {
    use super::{raw_desc, raw_window, shown_bytes};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn a_view_shows_whole_rows_up_to_64_kib() {
        assert_eq!(shown_bytes(0), 0);
        assert_eq!(shown_bytes(4), 16);
        assert_eq!(shown_bytes(16), 16);
        assert_eq!(shown_bytes(100), 112);
        assert_eq!(shown_bytes(256), 256);
        assert_eq!(shown_bytes(64 << 10), 64 << 10);
        // (The title's heap holds bigger sizes in slots it does not use.)
        assert_eq!(shown_bytes(969_472), 64 << 10);
        assert_eq!(shown_bytes(u32::MAX), 64 << 10);
    }

    /// The console places constant buffer views on 16 bytes, which a raw view
    /// takes; the host's constant buffer views wanted 256.
    #[test]
    fn a_raw_view_begins_on_16_bytes_and_ends_with_its_buffer() {
        let width = 1 << 20;
        assert_eq!(raw_window(0, 256, width), Some((0, 64)));
        assert_eq!(raw_window(16, 112, width), Some((4, 28)));
        assert_eq!(raw_window(0x1_2340, 64 << 10, width), Some((0x48d0, 16_384)));
        // Off 16 bytes: no raw view (a copy of its own bytes begins at 0).
        assert_eq!(raw_window(8, 256, width), None);
        assert_eq!(raw_window(4, 16, width), None);
        // Nothing to show, or at the buffer's end.
        assert_eq!(raw_window(16, 0, width), None);
        assert_eq!(raw_window(width, 16, width), None);
        // Cut at the end, in whole elements.
        assert_eq!(raw_window(width - 32, 256, width), Some(((width - 32) / 4, 8)));
        assert_eq!(raw_window(16, 18, width), Some((4, 4)));
        // A buffer of unknown width (`HostHeap::raw_constant_at`).
        assert_eq!(raw_window(1 << 40, 64, u64::MAX), Some((1 << 38, 16)));
    }

    #[test]
    fn the_description_is_a_raw_buffer_views() {
        let desc = raw_desc((12, 28));
        assert_eq!(desc.Format, DXGI_FORMAT_R32_TYPELESS);
        assert_eq!(desc.ViewDimension, D3D12_SRV_DIMENSION_BUFFER);
        assert_eq!(desc.Shader4ComponentMapping, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING);
        // SAFETY: the member its dimension says.
        let buffer = unsafe { desc.Anonymous.Buffer };
        assert_eq!((buffer.FirstElement, buffer.NumElements), (12, 28));
        assert_eq!(buffer.StructureByteStride, 0);
        assert_eq!(buffer.Flags, D3D12_BUFFER_SRV_FLAG_RAW);
    }
}
