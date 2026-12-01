//! The water light's tile lists on a host of 32-lane waves: one list slot a lane.
//!
//! `water_shading:CS_TransmissionVolumetrics_GenerateTiles` (the title, 1.0.2.1) puts every water
//! tile into one of two lists: tiles without lamps from the front, tiles with lamps from the
//! back. The console takes the slots for a whole 64-lane wave at once: the wave's first lane
//! adds the wave's count to the list's counter, and every lane's slot is that lane's rank
//! among the wave's lanes on top of what the counter held. Run as two host waves, the rank of
//! a lane of the second half needs the first half's lane mask, exchanged through group memory.
//! On an RTX 4070 (TaynanGT's run 421, frame 2822) the tiles the second half listed overwrote
//! as many slots of the first half, a few slots in: those tiles got no light that frame and the
//! water was dark there (blocks of 16 x 16 pixels around boats and piers).
//!
//! Here every lane of the list takes its own slot: it adds 1 to the counter and its slot is
//! what the counter held. Slots are still each given once and the counters end the same; only
//! the order within a list differs, which nothing reads. No lane mask, no first lane and no
//! exchange between the halves is left in the two appends.
//!
//! The change is made in the console program's own code, before translation: the instructions
//! kept are the program's (its atomic add, its waits, its load of the list's size), moved to
//! the front of each append, with the rest of the append made no-operations. Branch targets
//! and the code after the appends keep their places. Only the one program known byte for byte
//! (its container's digest, its length and the hash of its code) on a host whose waves are at
//! most 32 lanes: every other translation is as without it.
//!
//! From TaynanGT, after fxceless cd935520 and xss3009's "Fix transmission
//! tile allocation on wave32 hosts" (69e7e00). `VICTORY_WATER_TILE_SLOTS=0` leaves the program
//! as it is; on by default (a picture fix). Read once; part of the shader cache's key.

use crate::native::{HwStage, NativeProgram};

/// The container's digest (bytes 4..20 of the container).
pub(super) const CONTAINER: [u8; 16] = [
    0xf5, 0xd1, 0x0c, 0xde, 0x74, 0x33, 0x37, 0x82, 0xf3, 0x0f, 0x9b, 0xb5, 0x56, 0xc0, 0x73, 0xd4,
];
/// The program's length and the FNV-1a hash of its bytes.
const BYTES: usize = 2112;
const CODE: u64 = 0x377a_8d97_4fb8_631f;

/// `v_mov_b32 v5, 0` (its source becomes the constant 1) and a `s_nop`.
const MOVE_ZERO: usize = 0x6c4;
const NOP: usize = 0x6d8;

/// An append: where it is, and the pieces of it that stay, in order.
struct Append {
    body: std::ops::Range<usize>,
    kept: &'static [std::ops::Range<usize>],
}

/// Tiles without lamps: `buffer_atomic_add v5, .., 0 glc`, `s_waitcnt vmcnt(0)`.
const FRONT: Append = Append {
    body: 0x6a8..0x704,
    kept: &[0x6dc..0x6e4, 0x6f0..0x6f4],
};
/// Tiles with lamps: `buffer_atomic_add v5, .., offset:32 glc`, the load of the list's size,
/// `s_waitcnt vmcnt(0)`, `s_waitcnt lgkmcnt(0)`. The reversal of the slot that follows stays.
const BACK: Append = Append {
    body: 0x70c..0x774,
    kept: &[0x740..0x748, 0x74c..0x754, 0x75c..0x760, 0x770..0x774],
};

/// The class test at 0x6a0, `v_cmpx_eq_u32 exec, 0, v10` (the lanes whose tile has no lamp
/// take the front list), and what [`local_plain`] makes it, `v_cmpx_eq_u32 exec, v10, v10`.
const CLASS: usize = 0x6a0;
const CLASS_WAS: u32 = 0x7DA4_1480;
const CLASS_ALL: u32 = 0x7DA4_150A;

/// `VICTORY_WATER_TILE_SLOTS`: on unless `=0`.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WATER_TILE_SLOTS").is_none_or(|v| v != "0"))
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Whether `native` is the program this change knows byte for byte.
fn known(native: &NativeProgram) -> bool {
    native.stage == HwStage::Cs && native.wave64 && native.code.len() == BYTES && fnv(&native.code) == CODE
}

/// `VICTORY_WATER_LOCAL_PLAIN=1`: the tiles with lamps go to the front list too, lit by
/// `_Tiled` as any other water tile, without the lamps' glow in the water's volume (a small
/// difference from the console). For a host where `_Tiled_LocalLights`, which lights the back
/// list, does not end: its lanes loop until the translation's round limit stops the program,
/// so those tiles keep no light and the one dispatch costs 8.5 ms of the card (foxhound's boat
/// scene on an RTX 4070 SUPER; replayed, the dark block gone, 55.6 -> 45.9 ms of card time a
/// frame). Off by default here until that program is seen looping on this translation.
/// From readmet3xt-lab/foxhound 85b56b99 (part 4's P2).
fn local_plain() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WATER_LOCAL_PLAIN").is_some_and(|v| v == "1"))
}

/// Rewrites the known program as its switches ask ([`on`]: the two appends; [`local_plain`]:
/// the class test, so every tile takes the front list and the back list's append runs for no
/// lane); any other program is left as it is. Returns whether it changed the program.
pub(super) fn rewrite(native: &mut NativeProgram) -> bool {
    if !known(native) {
        return false;
    }
    let mut changed = false;
    if on() {
        appends_one_a_lane(&mut native.code);
        changed = true;
    }
    if local_plain() {
        changed |= class_all(&mut native.code);
    }
    changed
}

/// The class test made true for every lane, if it holds the word expected there.
fn class_all(code: &mut [u8]) -> bool {
    if code.get(CLASS..CLASS + 4) != Some(&CLASS_WAS.to_le_bytes()[..]) {
        return false;
    }
    code[CLASS..CLASS + 4].copy_from_slice(&CLASS_ALL.to_le_bytes());
    true
}

/// The rewrite of `code`, a program of [`BYTES`] bytes: each append becomes the move of 1
/// into v5 and the append's kept pieces, then no-operations to its old end.
fn appends_one_a_lane(code: &mut [u8]) {
    let before = code.to_vec();
    let mut one: [u8; 4] = before[MOVE_ZERO..MOVE_ZERO + 4].try_into().expect("four bytes");
    // The source operand's nine bits: 0x80 is the constant 0, 0x81 the constant 1.
    one[0] |= 1;
    let nop: [u8; 4] = before[NOP..NOP + 4].try_into().expect("four bytes");
    for append in [FRONT, BACK] {
        let mut new = one.to_vec();
        for piece in append.kept {
            new.extend_from_slice(&before[piece.clone()]);
        }
        let body = &mut code[append.body];
        debug_assert!(new.len() <= body.len() && body.len().is_multiple_of(4));
        body[..new.len()].copy_from_slice(&new);
        for word in body[new.len()..].chunks_exact_mut(4) {
            word.copy_from_slice(&nop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program of the known length with the two instructions the rewrite copies and marks
    /// in the pieces it keeps, so the result can be read back piece by piece.
    fn stand_in() -> Vec<u8> {
        let mut code = vec![0xaa; BYTES];
        code[MOVE_ZERO..MOVE_ZERO + 4].copy_from_slice(&0x7e0a_0280u32.to_le_bytes());
        code[NOP..NOP + 4].copy_from_slice(&0xbf80_0000u32.to_le_bytes());
        for (n, piece) in FRONT.kept.iter().chain(BACK.kept).enumerate() {
            code[piece.clone()].fill(n as u8 + 1);
        }
        code
    }

    /// Another program (here one of the same length whose bytes differ) is left as it is.
    #[test]
    fn another_program_is_left_as_it_is() {
        let code = stand_in();
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 32,
            layout: Vec::new(),
            used: Vec::new(),
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: 0,
                threads: [8, 8, 1],
            }),
            code: code.clone(),
        };
        assert!(!rewrite(&mut native));
        assert_eq!(native.code, code);
    }

    /// Each append becomes one add a lane, its kept pieces in order, and keeps its length;
    /// nothing outside the two appends moves.
    #[test]
    fn an_append_becomes_one_add_a_lane_and_keeps_its_length() {
        let before = stand_in();
        let mut code = before.clone();
        appends_one_a_lane(&mut code);
        let one = 0x7e0a_0281u32.to_le_bytes();
        let nop = 0xbf80_0000u32.to_le_bytes();
        assert_eq!(code.len(), before.len());
        // Front: the move of 1, the add (8 bytes of mark 1), the wait (4 bytes of mark 2).
        assert_eq!(&code[0x6a8..0x6ac], &one);
        assert_eq!(&code[0x6ac..0x6b4], &[1; 8]);
        assert_eq!(&code[0x6b4..0x6b8], &[2; 4]);
        assert!(code[0x6b8..0x704].chunks_exact(4).all(|w| w == nop));
        // Back: the move, the add (mark 3), the size (mark 4), the two waits (marks 5, 6).
        assert_eq!(&code[0x70c..0x710], &one);
        assert_eq!(&code[0x710..0x718], &[3; 8]);
        assert_eq!(&code[0x718..0x720], &[4; 8]);
        assert_eq!(&code[0x720..0x724], &[5; 4]);
        assert_eq!(&code[0x724..0x728], &[6; 4]);
        assert!(code[0x728..0x774].chunks_exact(4).all(|w| w == nop));
        // Nothing outside the two appends moved.
        assert_eq!(&code[..0x6a8], &before[..0x6a8]);
        assert_eq!(&code[0x704..0x70c], &before[0x704..0x70c]);
        assert_eq!(&code[0x774..], &before[0x774..]);
    }

    /// The class test becomes true for every lane (both compares on v10) only where it holds
    /// the word as built.
    #[test]
    fn the_class_test_takes_every_lane_only_as_built() {
        let mut code = vec![0u8; BYTES];
        code[CLASS..CLASS + 4].copy_from_slice(&CLASS_WAS.to_le_bytes());
        assert!(class_all(&mut code));
        assert_eq!(code[CLASS..CLASS + 4], CLASS_ALL.to_le_bytes());
        assert!(!class_all(&mut code), "not twice");
        // VOPC: src0 in the low nine bits (0x80 the constant 0, 0x10a v10), vsrc1 above.
        assert_eq!(CLASS_WAS & 0x1ff, 0x80);
        assert_eq!(CLASS_ALL & 0x1ff, 0x10a);
        assert_eq!(CLASS_WAS >> 9, CLASS_ALL >> 9);
    }
}
