//! The image a hold of the reflections (`crate::ambient`'s `hold`) acts on,
//! after a dispatch of the title's program it follows: a 2D R32_UINT image
//! (holding R9G9B9E5) at one of the program's places
//! (`crate::ambient::hold_places`). Only those places are looked at: another
//! R32_UINT image of the tables need not hold light, and the hold would
//! write over its numbers. (As kylepelham/El1xr PR #111's `reflect_views`;
//! trustno1-coder/VIctory-NVIDIA PR #818 searched the whole tables after.)

use super::*;
use crate::ambient::{Role, Views};

impl State {
    /// After a dispatch of `p` in `role` (`Role::holds_image`): the image it
    /// wrote held (`crate::ambient::after`). False if nothing was recorded.
    pub(super) fn ambient_hold(&self, list: &HostList, p: &HostPipeline, role: Role) -> bool {
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        // The view at that place of the program's tables, as
        // `State::ambient` finds the stand-in's images.
        let entry = |(slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == ResourceType::Uav
                    && u.root == RootType::Table
                    && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let View::Unordered(resource, ..) = view else {
                return None;
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
        };
        let image = crate::ambient::hold_places(role).iter().find_map(|&at| entry(at).filter(|(d, _)| fits(d)));
        let Some((of, image)) = image else {
            once!(?role, program = %p.name, "no hold of the reflections: no 2D R32_UINT image at the program's places");
            return false;
        };
        crate::ambient::after(
            list,
            role,
            &Views {
                image,
                depth: None,
                size: [of.Width as u32, of.Height],
                slices: 1,
                depth_size: [of.Width as u32, of.Height],
            },
        )
    }
}

/// A 2D image of one layer in the format the holds read (R32_UINT, holding
/// R9G9B9E5).
fn fits(d: &D3D12_RESOURCE_DESC) -> bool {
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 42 && d.DepthOrArraySize == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_flat_r32_uint_image_is_held() {
        let texture = |format: i32, layers: u16| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: layers,
            Format: DXGI_FORMAT(format),
            ..Default::default()
        };
        assert!(fits(&texture(42, 1)));
        assert!(!fits(&texture(26, 1)));
        assert!(!fits(&texture(42, 2)));
        let mut buffer = texture(42, 1);
        buffer.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        assert!(!fits(&buffer));
    }
}
