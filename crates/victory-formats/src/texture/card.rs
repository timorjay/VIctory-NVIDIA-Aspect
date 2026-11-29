//! [`Layout::detile`] as a compute shader: the HLSL the host compiles
//! ([`SHADER`]), the root constants of one subresource's dispatch
//! ([`part`]), and [`word`], the shader's `main` written again in Rust
//! line for line, so that the tests here hold the shader's arithmetic to
//! the detiler's byte for byte on any machine, with no card.
//!
//! One thread writes one 32-bit word of a row of the linear subresource:
//! a word of an element of 4 bytes or more, or the 4 or 2 elements of 1 or
//! 2 bytes the word holds. The address of an element is [`Layout::offset`]'s:
//! the slice and the mip's place, then for linear memory the row and
//! column, else the block's place in the mip and the pattern's offset
//! inside the block, with the mip tail's shift. The pattern tables
//! ([`Layout::pattern`]) are spreads of coordinate bits onto address bits,
//! so the shader gets each axis's bit positions (four bits each, in two
//! words) and spreads the coordinate itself; [`part`] checks that the
//! spread gives every entry of the tables and refuses a layout where it
//! does not.
//!
//! Covered: every layout [`Layout::addressable`] says the detiler covers,
//! that is linear, `SW_256B_S/D`, `SW_4KB_S/D`, `SW_64KB_S/D` (thin, mip
//! tails, arrays, block compression) and the thick 3D `S` modes, single
//! sampled, up to 2 GiB. Not covered: the pipe and bank XOR modes (`_X`,
//! `_T`) and MSAA, which the detiler does not address either (their
//! contents are not uploaded at all), and layouts past 2 GiB (the shader
//! counts in 32 bits).
//!
//! The design (a plain copy of the tiled bytes, a compute shader writing
//! a linear buffer laid out as the host texture's subresources, copies
//! from it into the texture) is Xenia's (`texture_load_*.cs`, reading its
//! card-side copy of guest memory) and RPCS3's (`cs_deswizzle_3d`); in
//! the VIctory forks fxceless/victory-fork 3461f52faa (`gpudetile.rs`) and
//! kylepelham/El1xr (`texture/gpu_detile.rs`, `VICTORY_GPU_DETILE`) have
//! one with the pattern tables in the staging buffer. Ours spreads bits
//! instead of reading tables and records the shader in the list, where
//! the texture's copy is (`victory-gpu` `texture/card.rs`).

use super::{Error, Layout, Swizzle};

/// The shader, `cs_5_1`, its root signature inside: the root constants of
/// [`part`] (the cbuffer's order is [`C`]'s), the tiled bytes (a root SRV)
/// and the linear buffer (a root UAV).
pub const SHADER: &str = r#"
#define RS "RootConstants(num32BitConstants=26, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) {
    uint flags;       // bit 0: linear memory
    uint n;           // element bytes: 1, 2, 4, 8 or 16
    uint width;       // the mip's elements across, down, and its depth slices
    uint height;
    uint depth;
    uint first;       // the array slice (0 for a 3D texture)
    uint slab;        // depth slices one slice of the layout holds
    uint slice_size;
    uint mip_offset;
    uint pitch;       // the mip's padded width in elements
    uint bw;          // the block's elements across and down
    uint bh;
    uint block_log2;  // log2 of the block's bytes
    uint tx;          // where the mip lies in the tail block
    uint ty;
    uint dst;         // where the subresource starts in the linear buffer
    uint row_pitch;
    uint depth_pitch;
    uint words;       // 32-bit words a row of the subresource holds
    uint raw_size;    // bytes of the tiled copy (a multiple of 4)
    uint x_lo;        // address bit of each coordinate bit, 4 bits each:
    uint x_hi;        // bits 0-7 in lo, 8-15 in hi
    uint y_lo;
    uint y_hi;
    uint z_lo;
    uint z_hi;
};
ByteAddressBuffer tiled : register(t0);
RWByteAddressBuffer rows_out : register(u0);

uint spread(uint c, uint lo, uint hi) {
    uint v = 0u;
    [unroll]
    for (uint i = 0u; i < 16u; i++) {
        uint to = (i < 8u ? lo >> (4u * i) : hi >> (4u * (i - 8u))) & 15u;
        v |= ((c >> i) & 1u) << to;
    }
    return v;
}

uint element(uint x, uint y, uint z) {
    uint zz = first + z;
    uint base = (zz / slab) * slice_size + mip_offset;
    if ((flags & 1u) != 0u) {
        return base + (y * pitch + x) * n;
    }
    uint inner = zz % slab;
    x += tx;
    y += ty;
    uint row = (((y / bh) * (pitch / bw)) << block_log2) + (spread(y % bh, y_lo, y_hi) | spread(inner, z_lo, z_hi));
    uint column = ((x / bw) << block_log2) + spread(x % bw, x_lo, x_hi);
    return base + row + column;
}

uint fetch(uint at) {
    return at + 4u <= raw_size ? tiled.Load(at) : 0u;
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= words || id.y >= height || id.z >= depth) {
        return;
    }
    uint v = 0u;
    if (n >= 4u) {
        uint per = n >> 2;
        v = fetch(element(id.x / per, id.y, id.z) + 4u * (id.x % per));
    } else {
        uint per = 4u / n;
        uint keep = n == 1u ? 0xffu : 0xffffu;
        [unroll]
        for (uint k = 0u; k < 4u; k++) {
            uint x = id.x * per + k;
            if (k < per && x < width) {
                uint a = element(x, id.y, id.z);
                v |= ((fetch(a & ~3u) >> ((a & 3u) * 8u)) & keep) << (k * n * 8u);
            }
        }
    }
    rows_out.Store(dst + id.z * depth_pitch + id.y * row_pitch + id.x * 4u, v);
}
"#;

/// The root constants' places, in [`SHADER`]'s cbuffer order.
#[allow(non_snake_case)]
pub mod C {
    pub const FLAGS: usize = 0;
    pub const N: usize = 1;
    pub const WIDTH: usize = 2;
    pub const HEIGHT: usize = 3;
    pub const DEPTH: usize = 4;
    pub const FIRST: usize = 5;
    pub const SLAB: usize = 6;
    pub const SLICE_SIZE: usize = 7;
    pub const MIP_OFFSET: usize = 8;
    pub const PITCH: usize = 9;
    pub const BW: usize = 10;
    pub const BH: usize = 11;
    pub const LOG2: usize = 12;
    pub const TX: usize = 13;
    pub const TY: usize = 14;
    pub const DST: usize = 15;
    pub const ROW_PITCH: usize = 16;
    pub const DEPTH_PITCH: usize = 17;
    pub const WORDS: usize = 18;
    pub const RAW_SIZE: usize = 19;
    pub const X_LO: usize = 20;
    pub const Y_LO: usize = 22;
    pub const Z_LO: usize = 24;
    /// How many there are.
    pub const COUNT: usize = 26;
}

/// One subresource's dispatch: its root constants and its thread groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub constants: [u32; C::COUNT],
    pub groups: [u32; 3],
}

impl Part {
    /// The byte after the last word the dispatch writes in the linear
    /// buffer: the last row's word may run up to 3 bytes past its bytes.
    pub fn end(&self) -> u64 {
        let c = &self.constants;
        let rows = u64::from(c[C::HEIGHT] - 1) * u64::from(c[C::ROW_PITCH]);
        let slices = u64::from(c[C::DEPTH] - 1) * u64::from(c[C::DEPTH_PITCH]);
        u64::from(c[C::DST]) + slices + rows + 4 * u64::from(c[C::WORDS])
    }
}

/// The bytes the tiled copy is padded to: the shader reads whole words.
pub fn raw_size(tiled_len: u64) -> u64 {
    tiled_len.next_multiple_of(4)
}

/// One axis's pattern table as the bit positions the shader spreads a
/// coordinate onto, four bits each (lo: coordinate bits 0-7, hi: 8-15);
/// `None` if the table is not such a spread.
fn bits(table: &[u32]) -> Option<[u32; 2]> {
    if table.is_empty() {
        return Some([0, 0]);
    }
    if !table.len().is_power_of_two() || table.len() > 1 << 16 {
        return None;
    }
    let count = table.len().trailing_zeros();
    let mut packed = [0u32; 2];
    for i in 0..count {
        let one = table[1 << i];
        if !one.is_power_of_two() || one.trailing_zeros() > 15 {
            return None;
        }
        packed[(i / 8) as usize] |= one.trailing_zeros() << (4 * (i % 8));
    }
    let every = (0..table.len() as u32).all(|c| spread(c, packed[0], packed[1]) == table[c as usize]);
    every.then_some(packed)
}

/// The dispatch that detiles mip `mip` of array slice `slice` (3D: every
/// depth slice of the mip, `slice` 0) of `tiled_len` bytes of the layout's
/// memory (all of it, or [`Layout::bytes_from`] the mip) into a linear
/// buffer at `dst`, rows `row_pitch` bytes apart and depth slices
/// `depth_pitch`, `linear_len` bytes from `dst` on being the
/// subresource's: the same arguments [`Layout::detile`] takes, and the
/// same errors where it fails. [`Error::Unsupported`] also for a layout the
/// shader does not cover (see the module's notes) and for offsets past
/// 32 bits.
#[allow(clippy::too_many_arguments)]
pub fn part(
    layout: &Layout,
    mip: u32,
    slice: u32,
    dst: u64,
    row_pitch: u64,
    depth_pitch: u64,
    linear_len: u64,
    tiled_len: u64,
) -> Result<Part, Error> {
    // The checks of `Layout::walk`, in its order.
    let m = layout.mips.get(mip as usize).ok_or(Error::Invalid)?;
    let first = if layout.desc.dimension == super::Dimension::Tex3d {
        if slice != 0 {
            return Err(Error::Invalid);
        }
        0
    } else {
        slice
    };
    if first >= layout.slices {
        return Err(Error::Invalid);
    }
    if !layout.addressable() {
        return Err(Error::Unsupported);
    }
    let n = u64::from(layout.desc.element_bytes);
    let bytes = u64::from(m.width) * n;
    let slice_bytes = u64::from(m.height - 1) * row_pitch + bytes;
    if m.depth > 1 && depth_pitch < slice_bytes {
        return Err(Error::TooSmall);
    }
    let need = u64::from(m.depth - 1) * depth_pitch + slice_bytes;
    if tiled_len < layout.bytes_from(mip) || linear_len < need || row_pitch < bytes {
        return Err(Error::TooSmall);
    }
    // The shader's own limits: 32-bit offsets, and patterns that are
    // spreads of coordinate bits.
    let linear = layout.desc.swizzle == Swizzle::LINEAR;
    let words = bytes.div_ceil(4);
    let end = dst + need + 4;
    let fits = layout.size < 1 << 31
        && end < 1 << 32
        && row_pitch < 1 << 32
        && depth_pitch < 1 << 32
        && raw_size(tiled_len) < 1 << 32
        && m.height <= 65535
        && m.depth <= 65535;
    if !fits {
        return Err(Error::Unsupported);
    }
    let [x, y, z] = if linear {
        [[0, 0]; 3]
    } else {
        let [x, y, z] = &layout.pattern;
        let (Some(x), Some(y), Some(z)) = (bits(x), bits(y), bits(z)) else {
            return Err(Error::Unsupported);
        };
        [x, y, z]
    };
    let (block_w, block_h) = if linear { (1, 1) } else { (layout.block[0], layout.block[1]) };
    let tail = m.tail.unwrap_or(super::Tail { offset: 0, x: 0, y: 0 });
    let mut constants = [0u32; C::COUNT];
    constants[C::FLAGS] = u32::from(linear);
    constants[C::N] = layout.desc.element_bytes;
    constants[C::WIDTH] = m.width;
    constants[C::HEIGHT] = m.height;
    constants[C::DEPTH] = m.depth;
    constants[C::FIRST] = first;
    constants[C::SLAB] = if layout.thick { layout.block[2] } else { 1 };
    constants[C::SLICE_SIZE] = layout.slice_size as u32;
    constants[C::MIP_OFFSET] = m.offset as u32;
    constants[C::PITCH] = m.pitch;
    constants[C::BW] = block_w;
    constants[C::BH] = block_h;
    constants[C::LOG2] = layout.alignment.trailing_zeros();
    constants[C::TX] = tail.x;
    constants[C::TY] = tail.y;
    constants[C::DST] = dst as u32;
    constants[C::ROW_PITCH] = row_pitch as u32;
    constants[C::DEPTH_PITCH] = depth_pitch as u32;
    constants[C::WORDS] = words as u32;
    constants[C::RAW_SIZE] = raw_size(tiled_len) as u32;
    constants[C::X_LO..C::X_LO + 2].copy_from_slice(&x);
    constants[C::Y_LO..C::Y_LO + 2].copy_from_slice(&y);
    constants[C::Z_LO..C::Z_LO + 2].copy_from_slice(&z);
    Ok(Part {
        constants,
        groups: [(words as u32).div_ceil(64), m.height, m.depth],
    })
}

// [`SHADER`] in Rust, function for function, in its 32-bit arithmetic
// (HLSL's `uint` wraps; its shifts here are all below 32).

fn spread(c: u32, lo: u32, hi: u32) -> u32 {
    let mut v = 0u32;
    for i in 0..16u32 {
        let to = (if i < 8 { lo >> (4 * i) } else { hi >> (4 * (i - 8)) }) & 15;
        v |= ((c >> i) & 1) << to;
    }
    v
}

fn element(c: &[u32; C::COUNT], x: u32, y: u32, z: u32) -> u32 {
    let zz = c[C::FIRST].wrapping_add(z);
    let base = (zz / c[C::SLAB]).wrapping_mul(c[C::SLICE_SIZE]).wrapping_add(c[C::MIP_OFFSET]);
    if c[C::FLAGS] & 1 != 0 {
        return base.wrapping_add(y.wrapping_mul(c[C::PITCH]).wrapping_add(x).wrapping_mul(c[C::N]));
    }
    let inner = zz % c[C::SLAB];
    let x = x.wrapping_add(c[C::TX]);
    let y = y.wrapping_add(c[C::TY]);
    let (bw, bh) = (c[C::BW], c[C::BH]);
    let row = (((y / bh).wrapping_mul(c[C::PITCH] / bw)) << c[C::LOG2])
        .wrapping_add(spread(y % bh, c[C::Y_LO], c[C::Y_LO + 1]) | spread(inner, c[C::Z_LO], c[C::Z_LO + 1]));
    let column = ((x / bw) << c[C::LOG2]).wrapping_add(spread(x % bw, c[C::X_LO], c[C::X_LO + 1]));
    base.wrapping_add(row).wrapping_add(column)
}

/// `tiled` holds [`raw_size`] bytes (the copy, then zeros).
fn fetch(c: &[u32; C::COUNT], tiled: &[u8], at: u32) -> u32 {
    if at.wrapping_add(4) <= c[C::RAW_SIZE] {
        // (`ByteAddressBuffer.Load` ignores the low two bits.)
        let at = (at & !3) as usize;
        u32::from_le_bytes(tiled[at..at + 4].try_into().unwrap_or([0; 4]))
    } else {
        0
    }
}

/// The shader's thread `id`: the byte in the linear buffer it stores to
/// and the word it stores, or `None` for a thread past the subresource.
pub fn word(c: &[u32; C::COUNT], tiled: &[u8], id: [u32; 3]) -> Option<(u32, u32)> {
    if id[0] >= c[C::WORDS] || id[1] >= c[C::HEIGHT] || id[2] >= c[C::DEPTH] {
        return None;
    }
    let n = c[C::N];
    let mut v = 0u32;
    if n >= 4 {
        let per = n >> 2;
        v = fetch(c, tiled, element(c, id[0] / per, id[1], id[2]).wrapping_add(4 * (id[0] % per)));
    } else {
        let per = 4 / n;
        let keep = if n == 1 { 0xff } else { 0xffff };
        for k in 0..4u32 {
            let x = id[0].wrapping_mul(per).wrapping_add(k);
            if k < per && x < c[C::WIDTH] {
                let a = element(c, x, id[1], id[2]);
                v |= ((fetch(c, tiled, a & !3) >> ((a & 3) * 8)) & keep) << (k * n * 8);
            }
        }
    }
    let at = c[C::DST]
        .wrapping_add(id[2].wrapping_mul(c[C::DEPTH_PITCH]))
        .wrapping_add(id[1].wrapping_mul(c[C::ROW_PITCH]))
        .wrapping_add(id[0].wrapping_mul(4));
    Some((at, v))
}

/// Runs every thread of `part`'s dispatch, as the card does, on `tiled`
/// ([`raw_size`] bytes) into `linear`.
pub fn run(part: &Part, tiled: &[u8], linear: &mut [u8]) {
    let [gx, gy, gz] = part.groups;
    for z in 0..gz {
        for y in 0..gy {
            for x in 0..gx * 64 {
                if let Some((at, v)) = word(&part.constants, tiled, [x, y, z]) {
                    linear[at as usize..at as usize + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Desc, Dimension};
    use super::*;

    fn desc(dimension: Dimension, [w, h, d]: [u32; 3], mips: u32, bpe: u32, block: u32, swizzle: Swizzle) -> Desc {
        Desc {
            dimension,
            width: w,
            height: h,
            depth: d,
            mips,
            element_bytes: bpe,
            block,
            samples: 1,
            swizzle,
        }
    }

    /// Footprints as the host lays a texture's subresources out
    /// (`GetCopyableFootprints`): rows on 256 bytes, subresources on 512,
    /// mips of a slice together, slices one after the other; offset, row
    /// pitch and rows of each part of the levels from `from` on.
    fn footprints(l: &Layout, from: u32) -> (Vec<(u32, u32, u64, u64, u64)>, u64) {
        let slices = if l.desc.dimension == Dimension::Tex3d { 1 } else { l.desc.depth };
        let mut parts = vec![];
        let mut at = 0u64;
        for slice in 0..slices {
            for mip in from..l.desc.mips {
                let m = l.mips[mip as usize];
                let pitch = (u64::from(m.width) * u64::from(l.desc.element_bytes)).next_multiple_of(256);
                at = at.next_multiple_of(512);
                parts.push((mip, slice, at, pitch, u64::from(m.height)));
                at += pitch * u64::from(m.height) * u64::from(m.depth);
            }
        }
        (parts, at)
    }

    /// The shader's bytes against the detiler's, for every subresource
    /// from level `from` on, from the tiled bytes the levels need only.
    fn same_as_detile(d: &Desc, from: u32) -> usize {
        let l = Layout::new(d).unwrap();
        let tiled_len = l.bytes_from(from);
        let mut tiled: Vec<u8> = (0..tiled_len)
            .map(|i| (i.wrapping_mul(0x9e37_79b9).wrapping_add(i >> 13) >> 11) as u8)
            .collect();
        let (parts, total) = footprints(&l, from);
        let mut cpu = vec![0xccu8; total as usize];
        let mut card = vec![0x33u8; total as usize + 4];
        let raw = tiled.len();
        tiled.resize(raw_size(raw as u64) as usize, 0);
        for &(mip, slice, offset, pitch, rows) in &parts {
            let m = l.mips[mip as usize];
            let len = (pitch * rows * u64::from(m.depth)).min(total - offset);
            let out = &mut cpu[offset as usize..(offset + len) as usize];
            l.detile(&tiled[..raw], mip, slice, out, pitch as usize, (pitch * rows) as usize)
                .unwrap_or_else(|e| panic!("{d:?} mip {mip} slice {slice}: {e:?}"));
            let p = part(&l, mip, slice, offset, pitch, pitch * rows, len, raw as u64)
                .unwrap_or_else(|e| panic!("{d:?} mip {mip} slice {slice}: {e:?}"));
            assert!(p.end() <= total + 3, "{d:?} mip {mip}: writes past the buffer");
            run(&p, &tiled, &mut card);
            let bytes = (u64::from(m.width) * u64::from(l.desc.element_bytes)) as usize;
            for z in 0..u64::from(m.depth) {
                for y in 0..rows.min(u64::from(m.height)) {
                    let at = (offset + z * pitch * rows + y * pitch) as usize;
                    assert_eq!(
                        cpu[at..at + bytes],
                        card[at..at + bytes],
                        "{d:?} from {from}: mip {mip} slice {slice} row {y} depth {z}"
                    );
                }
            }
        }
        parts.len()
    }

    /// Every mode the detiler addresses, every element size, block
    /// compression, odd sizes, arrays, mip tails, thick volumes: the
    /// shader's bytes are the detiler's.
    #[test]
    fn the_shader_detiles_as_the_cpu_does() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        let thin = [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
        ];
        let mut parts = 0;
        for swizzle in thin {
            for bpe in [1, 2, 4, 8, 16] {
                for (extent, mips) in [([1, 1, 1], 1), ([73, 39, 1], 7), ([128, 64, 2], 8), ([300, 7, 1], 3)] {
                    parts += same_as_detile(&desc(Tex2d, extent, mips, bpe, 1, swizzle), 0);
                }
            }
            for bpe in [8, 16] {
                // Block compression: 4x4 texels an element.
                parts += same_as_detile(&desc(Tex2d, [109, 71, 1], 6, bpe, 4, swizzle), 0);
                parts += same_as_detile(&desc(Tex2d, [256, 256, 3], 9, bpe, 4, swizzle), 0);
            }
        }
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S] {
            for bpe in [1, 2, 4, 8, 16] {
                for (extent, mips) in [([64, 32, 16], 7), ([33, 17, 40], 6), ([8, 8, 128], 4), ([16, 16, 64], 4), ([5, 3, 2], 2)] {
                    parts += same_as_detile(&desc(Tex3d, extent, mips, bpe, 1, swizzle), 0);
                }
            }
        }
        parts += same_as_detile(&desc(Tex1d, [1000, 1, 1], 10, 4, 1, Swizzle::LINEAR), 0);
        parts += same_as_detile(&desc(Tex1d, [77, 1, 3], 4, 1, 1, Swizzle::LINEAR), 0);
        assert!(parts > 1500, "{parts}");
    }

    /// A texture uploaded from a level on: only the bytes those levels need
    /// are read and copied (`Layout::bytes_from`).
    #[test]
    fn the_shader_detiles_the_levels_from_a_first_one() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_D, Swizzle::SW_64KB_S] {
            for (bpe, block) in [(4, 1), (16, 4), (8, 4), (1, 1)] {
                let d = desc(Dimension::Tex2d, [512, 256, 1], 10, bpe, block, swizzle);
                for from in [1, 3, 6] {
                    let l = Layout::new(&d).unwrap();
                    assert!(l.bytes_from(from) <= l.size);
                    same_as_detile(&d, from);
                }
            }
        }
    }

    /// The layouts the detiler is checked against addrlib with
    /// (`layouts_match_addrlib`), through the shader.
    #[test]
    fn the_addrlib_layouts_detile_the_same() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        for (swizzle, dimension, bpe, block, extent, mips) in [
            (Swizzle::SW_256B_S, Tex2d, 1, 1, [83, 31, 1], 6),
            (Swizzle::SW_256B_D, Tex2d, 16, 4, [109, 71, 1], 6),
            (Swizzle::SW_4KB_S, Tex2d, 8, 1, [250, 175, 1], 8),
            (Swizzle::SW_4KB_S, Tex2d, 16, 1, [70, 70, 3], 4),
            (Swizzle::SW_4KB_D, Tex2d, 1, 1, [33, 17, 1], 6),
            (Swizzle::SW_64KB_S, Tex2d, 2, 1, [40, 9, 1], 3),
            (Swizzle::SW_64KB_S, Tex2d, 4, 1, [100, 60, 6], 7),
            (Swizzle::SW_64KB_S, Tex2d, 8, 1, [65, 33, 1], 7),
            (Swizzle::SW_64KB_D, Tex2d, 16, 4, [256, 256, 1], 9),
            (Swizzle::SW_64KB_D, Tex2d, 4, 1, [100, 60, 1], 7),
            (Swizzle::SW_64KB_D, Tex2d, 1, 1, [255, 129, 2], 8),
            (Swizzle::LINEAR, Tex2d, 4, 1, [30, 20, 1], 5),
            (Swizzle::LINEAR, Tex2d, 2, 1, [17, 9, 3], 5),
            (Swizzle::LINEAR, Tex1d, 4, 1, [1000, 1, 1], 10),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [64, 32, 16], 7),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [4, 4, 16], 5),
            (Swizzle::SW_4KB_S, Tex3d, 1, 1, [1, 1, 17], 2),
            (Swizzle::SW_64KB_S, Tex3d, 4, 1, [16, 16, 64], 4),
            (Swizzle::SW_64KB_S, Tex3d, 1, 1, [8, 8, 128], 4),
            (Swizzle::SW_64KB_S, Tex3d, 16, 1, [33, 17, 40], 6),
            (Swizzle::LINEAR, Tex3d, 4, 1, [9, 7, 5], 3),
        ] {
            same_as_detile(&desc(dimension, extent, mips, bpe, block, swizzle), 0);
        }
    }

    /// The bit positions give back every entry of every pattern table.
    #[test]
    fn spread_bits_are_the_pattern_tables() {
        for swizzle in [Swizzle::SW_256B_S, Swizzle::SW_256B_D, Swizzle::SW_4KB_S, Swizzle::SW_4KB_D, Swizzle::SW_64KB_S, Swizzle::SW_64KB_D] {
            for dimension in [Dimension::Tex2d, Dimension::Tex3d] {
                if dimension == Dimension::Tex3d && !matches!(swizzle.0, 5 | 9) {
                    continue;
                }
                for bpe in [1, 2, 4, 8, 16] {
                    let l = Layout::new(&desc(dimension, [64, 64, 8], 1, bpe, 1, swizzle)).unwrap();
                    for table in l.pattern.iter() {
                        let [lo, hi] = bits(table).unwrap();
                        for (c, &v) in table.iter().enumerate() {
                            assert_eq!(spread(c as u32, lo, hi), v);
                        }
                    }
                }
            }
        }
        // Not a spread: refused.
        assert_eq!(bits(&[0, 4, 2, 7]), None);
        assert_eq!(bits(&[0, 3]), None);
    }

    /// What the detiler refuses, the shader's part refuses alike; and what
    /// it cannot address (XOR modes, MSAA) or count (over 2 GiB) it refuses
    /// as unsupported.
    #[test]
    fn parts_fail_where_the_detiler_fails() {
        let l = Layout::new(&desc(Dimension::Tex2d, [100, 60, 2], 7, 4, 1, Swizzle::SW_64KB_D)).unwrap();
        let mut linear = vec![0u8; 1 << 20];
        let tiled = vec![0u8; l.size as usize];
        for (mip, slice, pitch, len, tiled_len) in [
            (9, 0, 512, 1 << 20, l.size),
            (0, 2, 512, 1 << 20, l.size),
            (0, 0, 256, 1 << 20, l.size),
            (0, 0, 512, 1000, l.size),
            (0, 0, 512, 1 << 20, 1000),
        ] {
            let m = l.mips.get(mip as usize).copied().unwrap_or(l.mips[0]);
            let expected = l.detile(&tiled[..tiled_len as usize], mip, slice, &mut linear[..len], pitch, pitch * m.height as usize);
            let got = part(&l, mip, slice, 0, pitch as u64, (pitch * m.height as usize) as u64, len as u64, tiled_len);
            assert_eq!(got.err(), expected.err(), "mip {mip} slice {slice} pitch {pitch} len {len} tiled {tiled_len}");
        }
        for swizzle in [Swizzle::SW_64KB_R_X, Swizzle::SW_64KB_S_X, Swizzle::SW_4KB_D_X, Swizzle::SW_64KB_D_T] {
            let l = Layout::new(&desc(Dimension::Tex2d, [64, 64, 1], 1, 4, 1, swizzle)).unwrap();
            assert_eq!(part(&l, 0, 0, 0, 256, 256 * 64, 1 << 20, l.size), Err(Error::Unsupported));
        }
        let mut msaa = desc(Dimension::Tex2d, [64, 64, 1], 1, 4, 1, Swizzle::SW_64KB_D);
        msaa.samples = 4;
        let l = Layout::new(&msaa).unwrap();
        assert_eq!(part(&l, 0, 0, 0, 256, 256 * 64, 1 << 20, l.size), Err(Error::Unsupported));
        let big = Layout::new(&desc(Dimension::Tex2d, [16384, 16384, 1], 1, 16, 1, Swizzle::SW_64KB_D)).unwrap();
        assert!(big.size >= 1 << 31);
        let pitch = 16384 * 16;
        assert_eq!(part(&big, 0, 0, 0, pitch, pitch * 16384, pitch * 16384, big.size), Err(Error::Unsupported));
    }
}
