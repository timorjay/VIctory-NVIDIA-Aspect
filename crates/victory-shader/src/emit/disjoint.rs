//! Group barriers left out between LDS writes that cannot meet, in a console
//! wave64 program run as two host waves of 32 (`split_lds` in `lower.rs`).
//!
//! There the two host waves meet (a group barrier with a shared-memory fence)
//! before every LDS access of a block every lane runs, so that what one half
//! wrote is seen by the other's later reads and what one half still reads is
//! not overwritten first. Between two writes whose bytes cannot be the same in
//! any lane of either half, no order is needed: a write after a write of other
//! bytes reads nothing and overwrites nothing the other half wrote since the
//! last meeting. With `VICTORY_DISJOINT_BARRIERS=1`
//! ([`super::disjoint_barriers`]) such meetings are left out:
//!
//! - right after the title's own `s_barrier` that waits for the group, the
//!   first LDS access's meeting (nothing touched LDS since);
//! - a read after a read (or after that `s_barrier`): reads do not race;
//! - writes and non-returning 32-bit atomics to constant dword slots below
//!   128, each touching only slots none of the writes since the last kept
//!   meeting touched ([`Phase::DisjointConst`]);
//! - writes and non-returning atomics through one address value that is a
//!   multiple of a stride (8 to 256 bytes, a multiple of 4), each touching
//!   only byte residues modulo that stride the others since the last kept
//!   meeting did not ([`Phase::DisjointStride`]): lane `i` at `s * n_i + o`
//!   and lane `j` at `s * n_j + o'` differ when `o` and `o'` differ modulo
//!   `s`.
//!
//! Anything else (a read after a write, a write after a read, a returning
//! atomic, any other memory access, the start of a block, a meeting the
//! lowering adds for its own exchanges) keeps the meeting and starts over.
//!
//! From ToLIManl/VIctory-Hydra (stage 14, `split_lds_step` in its
//! `emit/lds.rs`, `known_u32_stride` in its `bitcode.rs`, under its
//! `VICTORY_SHADER_OPT` bit `BARRIERS`). Their count: 67% fewer barriers on
//! disjoint constant-slot atomics, 60% fewer on stride-12 writes, the output
//! checked bit-exact against no elision on an RTX 3060 (wave32) and on WARP.
//! Here the stride's no-wrap bound also covers the widest offset a
//! `ds_write2st64` can give.

use crate::gfx10::Fields;
use crate::ir::{Inst, Value};

use super::bitcode::{Module, V};

/// What the LDS accesses since the last meeting of the two host waves were.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Phase {
    /// Not known: the next access gets its meeting.
    #[default]
    Unknown,
    /// Right after an `s_barrier` that waits for the group, no LDS access
    /// since.
    Synced,
    /// Only reads since the last meeting.
    Reading,
    /// Only writes and non-returning atomics to constant dword slots since
    /// the last meeting: bit `k` for dword `k`.
    DisjointConst { mask: u128 },
    /// Only writes and non-returning atomics through `addr`, a multiple of
    /// `stride`, since the last meeting: bit `k` for the dword at byte
    /// residue `4k` modulo `stride`.
    DisjointStride { addr: Value, stride: u32, mask: u64 },
}

/// The largest byte offset an LDS instruction's immediate can add to its
/// address (`ds_write2st64_b64` offset 255: 255 * 512, plus the last dword),
/// rounded up: the bound under which a stride's address may not wrap.
const OFFSET_BOUND: u64 = 1 << 20;

/// (byte offset, dwords) of each place an LDS write or non-returning atomic
/// writes, for the forms followed; `None` for any other instruction.
fn written(name: &str, offset0: u8, offset1: u8) -> Option<[(u32, u32); 2]> {
    let offset = u32::from(offset0) | u32::from(offset1) << 8;
    if let Some(rest) = name.strip_prefix("ds_write") {
        let dwords = match name.rsplit('_').next() {
            Some("b32") => 1,
            Some("b64") => 2,
            Some("b96") => 3,
            Some("b128") => 4,
            _ => return None,
        };
        if rest.starts_with('2') {
            let scale = 4 * dwords * if name.contains("st64") { 64 } else { 1 };
            return Some([(u32::from(offset0) * scale, dwords), (u32::from(offset1) * scale, dwords)]);
        }
        if matches!(rest, "_b32" | "_b64" | "_b96" | "_b128") {
            return Some([(offset, dwords), (0, 0)]);
        }
        return None;
    }
    let atomic = matches!(
        name,
        "ds_add_u32"
            | "ds_sub_u32"
            | "ds_and_b32"
            | "ds_or_b32"
            | "ds_xor_b32"
            | "ds_min_i32"
            | "ds_max_i32"
            | "ds_min_u32"
            | "ds_max_u32"
            | "ds_min_f32"
            | "ds_max_f32"
            | "ds_cmpst_b32"
    );
    atomic.then_some([(offset, 1), (0, 0)])
}

/// The bits of [`Phase::DisjointConst`] for the places `at` writes at
/// address `base` (one for every lane), or `None` if one is not a dword
/// slot below 128.
fn const_slots(base: u32, at: [(u32, u32); 2]) -> Option<u128> {
    let mut mask = 0u128;
    for (offset, dwords) in at {
        for k in 0..dwords {
            let byte = base.checked_add(offset)?.checked_add(4 * k)?;
            if !byte.is_multiple_of(4) || byte / 4 >= 128 {
                return None;
            }
            mask |= 1 << (byte / 4);
        }
    }
    (mask != 0).then_some(mask)
}

/// The bits of [`Phase::DisjointStride`] for the places `at` writes past an
/// address that is a multiple of `stride`, or `None` if one is not a whole
/// dword or past [`OFFSET_BOUND`].
fn stride_residues(stride: u32, at: [(u32, u32); 2]) -> Option<u64> {
    let mut mask = 0u64;
    for (offset, dwords) in at {
        for k in 0..dwords {
            let byte = offset.checked_add(4 * k)?;
            if !byte.is_multiple_of(4) || u64::from(byte) >= OFFSET_BOUND {
                return None;
            }
            mask |= 1 << ((byte % stride) / 4);
        }
    }
    (mask != 0).then_some(mask)
}

/// For the LDS access `inst` of a block every lane runs, after `phase`:
/// whether its meeting can be left out, and the phase after it. `addr` is
/// its address value and the module's value of it, if it has one as a
/// number.
pub(super) fn step(phase: Phase, inst: &Inst, m: &Module, addr: Option<(Value, V)>) -> (bool, Phase) {
    let name = inst.name();
    if name.starts_with("ds_read") {
        return (matches!(phase, Phase::Synced | Phase::Reading), Phase::Reading);
    }
    let key = match (&inst.fields, addr) {
        (
            Fields::Ds {
                offset0,
                offset1,
                gds: false,
                ..
            },
            Some((value, v)),
        ) => written(name, *offset0, *offset1).and_then(|at| {
            if let Some(base) = m.known_u32(v) {
                const_slots(base, at).map(|mask| Phase::DisjointConst { mask })
            } else {
                let stride = m.known_u32_stride(v, OFFSET_BOUND)?;
                stride_residues(stride, at).map(|mask| Phase::DisjointStride { addr: value, stride, mask })
            }
        }),
        _ => None,
    };
    let Some(key) = key else {
        return (phase == Phase::Synced, Phase::Unknown);
    };
    match (phase, key) {
        (Phase::Synced, key) => (true, key),
        (Phase::DisjointConst { mask: before }, Phase::DisjointConst { mask }) if before & mask == 0 => {
            (true, Phase::DisjointConst { mask: before | mask })
        }
        (
            Phase::DisjointStride {
                addr: a,
                stride: s,
                mask: before,
            },
            Phase::DisjointStride { addr, stride, mask },
        ) if a == addr && s == stride && before & mask == 0 => (
            true,
            Phase::DisjointStride {
                addr,
                stride,
                mask: before | mask,
            },
        ),
        (_, key) => (false, key),
    }
}

#[cfg(test)]
mod tests {
    use super::{OFFSET_BOUND, const_slots, stride_residues, written};
    use crate::emit::bitcode::{Bin, Module};

    #[test]
    fn the_places_an_lds_write_writes() {
        assert_eq!(written("ds_write_b32", 8, 0), Some([(8, 1), (0, 0)]));
        assert_eq!(written("ds_write_b64", 0, 1), Some([(256, 2), (0, 0)]));
        // write2: both offsets scaled by the element, st64 by 64 more.
        assert_eq!(written("ds_write2_b32", 1, 2), Some([(4, 1), (8, 1)]));
        assert_eq!(written("ds_write2_b64", 1, 2), Some([(8, 2), (16, 2)]));
        assert_eq!(written("ds_write2st64_b32", 1, 2), Some([(256, 1), (512, 1)]));
        assert_eq!(written("ds_add_u32", 4, 0), Some([(4, 1), (0, 0)]));
        // Not followed: bytes, halves, returning atomics, others.
        for name in ["ds_write_b8", "ds_write_b16", "ds_write_b16_d16_hi", "ds_add_rtn_u32", "ds_write_addtid_b32", "ds_read_b32"] {
            assert_eq!(written(name, 0, 0), None, "{name}");
        }
    }

    #[test]
    fn constant_slots_and_stride_residues() {
        assert_eq!(const_slots(4, [(0, 1), (0, 0)]), Some(0b10));
        assert_eq!(const_slots(0, [(4, 1), (8, 1)]), Some(0b110));
        assert_eq!(const_slots(2, [(0, 1), (0, 0)]), None, "not a dword");
        assert_eq!(const_slots(512, [(0, 1), (0, 0)]), None, "past slot 127");
        assert_eq!(stride_residues(12, [(8, 1), (0, 0)]), Some(0b100));
        assert_eq!(stride_residues(12, [(0, 1), (4, 1)]), Some(0b11));
        assert_eq!(stride_residues(12, [(12, 1), (0, 0)]), Some(0b1), "12 is residue 0");
        assert_eq!(stride_residues(8, [(0, 2), (0, 0)]), Some(0b11));
        assert_eq!(stride_residues(8, [(OFFSET_BOUND as u32, 1), (0, 0)]), None);
    }

    #[test]
    fn strides_are_proven_only_where_they_hold() {
        let mut m = Module::default();
        let b = m.new_block();
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t]);
        m.ptr(fty);
        let f = m.function("dx.op.flattenedThreadIdInGroup.i32", fty, None, false);
        let op = m.i32(96);
        let t = m.call(b, f, vec![op]);
        let k = |m: &mut Module, x| m.i32(x);
        let (three, two, four, twelve) = (k(&mut m, 3), k(&mut m, 2), k(&mut m, 4), k(&mut m, 12));
        let t8 = m.bin(b, Bin::Shl, t, three);
        assert_eq!(m.known_u32_stride(t8, OFFSET_BOUND), Some(8));
        let t4 = m.bin(b, Bin::Shl, t, two);
        let t12 = m.bin(b, Bin::Add, t8, t4);
        assert_eq!(m.known_u32_stride(t12, OFFSET_BOUND), Some(12), "a thread at most 1023: no wrap");
        let m12 = m.bin(b, Bin::Mul, t, twelve);
        assert_eq!(m.known_u32_stride(m12, OFFSET_BOUND), Some(12));
        let plus = m.bin(b, Bin::Add, t12, twelve);
        assert_eq!(m.known_u32_stride(plus, OFFSET_BOUND), Some(12));
        let off = m.bin(b, Bin::Add, t12, four);
        assert_eq!(m.known_u32_stride(off, OFFSET_BOUND), None, "12n + 4 is no multiple of 12");
        let one = k(&mut m, 1);
        let t2 = m.bin(b, Bin::Shl, t, one);
        assert_eq!(m.known_u32_stride(t2, OFFSET_BOUND), None, "below 8");
        // A value with no bound: 12 times it may wrap, 8 times it cannot
        // leave a multiple of 8.
        let x = m.phi(b, i32t);
        let x12 = m.bin(b, Bin::Mul, x, twelve);
        assert_eq!(m.known_u32_stride(x12, OFFSET_BOUND), None);
        let eight = k(&mut m, 8);
        let x8 = m.bin(b, Bin::Mul, x, eight);
        assert_eq!(m.known_u32_stride(x8, OFFSET_BOUND), Some(8));
        // A shift by a masked constant amount.
        let k31 = k(&mut m, 31);
        let masked = m.bin(b, Bin::And, three, k31);
        assert_eq!(m.known_u32(masked), Some(3));
        let x8 = m.bin(b, Bin::Shl, x, masked);
        assert_eq!(m.known_u32_stride(x8, OFFSET_BOUND), Some(8));
        assert_eq!(m.known_u32(x8), None);
    }
}
