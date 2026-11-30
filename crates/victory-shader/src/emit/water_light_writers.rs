//! Every lane still in the water's tiled light programs writes the tile's column of light
//! cells, not the one lane the program picks (`VICTORY_WATER_ALL_WRITE=0`: as built).
//!
//! `water_shading:CS_TransmissionVolumetrics_Tiled` and `_Tiled_LocalLights` (the title,
//! 1.0.2.1): each 8x8 tile works out its light per depth slab with wave sums, and the lane
//! that holds the tile's farthest depth (found through the least / greatest depth the group
//! keeps in LDS) stores the column's slices. The values stored are sums over the wave, the
//! same in every lane. On a host of 32-lane waves that lane's mask selected none of the lanes
//! in many tiles (foxhound's capture of a boat scene: 384 of the plain program's 3,334 tiles,
//! all of their pixels water, kept no light; dark 16x16 blocks on the water). Here the
//! `s_and_saveexec` that narrows EXEC to that lane becomes `s_mov` of EXEC, so the lanes in
//! the slab loop all store the same values, each at its own pixel's column. Replayed there:
//! tiles left without light 384 of 3,334 -> 10.
//!
//! Only the two programs known by container digest, length and the very words changed, on a
//! host whose waves are at most 32 lanes ([`super::host_form`]); any other is left as it is.
//! From readmet3xt-lab/foxhound 85b56b99 (part 4's P2). Read once; part of the shader
//! cache's key.

use crate::native::{HwStage, NativeProgram};

/// `_Tiled`'s container digest.
const TILED: [u8; 16] = [0x24, 0x12, 0x6c, 0x14, 0xdc, 0x76, 0x19, 0xb0, 0x82, 0xef, 0x57, 0x12, 0x96, 0x03, 0x88, 0x90];
/// `_Tiled_LocalLights`' container digest.
const LOCAL_LIGHTS: [u8; 16] = [0x70, 0x99, 0xa5, 0x7f, 0xde, 0xd1, 0x42, 0x61, 0x3b, 0x44, 0xf4, 0x10, 0x46, 0x3d, 0x6b, 0xe6];

/// (offset, the instruction there, what it becomes): `s_and_saveexec_b64 sD, sM` ->
/// `s_mov_b64 sD, exec`.
const TILED_SITES: [(usize, u32, u32); 3] =
    [(0x2da4, 0xBE86_2406, 0xBE86_047E), (0x31c0, 0xBE98_2400, 0xBE98_047E), (0x3644, 0xBE98_2400, 0xBE98_047E)];
const LOCAL_SITES: [(usize, u32, u32); 3] =
    [(0x4d20, 0xBE86_244A, 0xBE86_047E), (0x5128, 0xBE98_244A, 0xBE98_047E), (0x55a8, 0xBE98_244A, 0xBE98_047E)];

/// `VICTORY_WATER_ALL_WRITE`: on unless `=0`.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WATER_ALL_WRITE").is_none_or(|v| v != "0"))
}

/// Patches `native` if it is one of the two programs as built for the console (and the
/// switch is on). Returns whether it changed the program.
pub(super) fn rewrite(digest: &[u8; 16], native: &mut NativeProgram) -> bool {
    let (sites, len) = match *digest {
        TILED => (&TILED_SITES, 14528),
        LOCAL_LIGHTS => (&LOCAL_SITES, 22592),
        _ => return false,
    };
    if !on() || native.stage != HwStage::Cs || !native.wave64 || native.code.len() != len {
        return false;
    }
    patch(&mut native.code, sites)
}

/// Each site's word replaced, if every site holds the word expected there; else nothing.
fn patch(code: &mut [u8], sites: &[(usize, u32, u32)]) -> bool {
    let word = |code: &[u8], at: usize| code.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")));
    if sites.iter().any(|&(at, was, _)| word(code, at) != Some(was)) {
        return false;
    }
    for &(at, _, now) in sites {
        code[at..at + 4].copy_from_slice(&now.to_le_bytes());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sites change only when every one holds its expected word; the moves keep the
    /// destination register and take EXEC (source 0x7e).
    #[test]
    fn the_sites_change_only_as_built() {
        let mut code = vec![0u8; 14528];
        for &(at, was, _) in &TILED_SITES {
            code[at..at + 4].copy_from_slice(&was.to_le_bytes());
        }
        let mut other = code.clone();
        other[TILED_SITES[2].0] ^= 1;
        let before = other.clone();
        assert!(!patch(&mut other, &TILED_SITES));
        assert_eq!(other, before, "a program not as built is left as it is");
        assert!(patch(&mut code, &TILED_SITES));
        for &(at, was, now) in TILED_SITES.iter().chain(&LOCAL_SITES) {
            assert_eq!(was & 0xFFFF_FF00, (now & 0xFFFF_0000) | 0x2400, "s_and_saveexec_b64 at {at:#x}");
            assert_eq!(now & 0xFF, 0x7E, "from EXEC");
        }
        for &(at, _, now) in &TILED_SITES {
            assert_eq!(u32::from_le_bytes(code[at..at + 4].try_into().unwrap()), now);
        }
    }
}
