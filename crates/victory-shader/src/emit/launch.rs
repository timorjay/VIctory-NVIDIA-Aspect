//! The amplification shader the host puts in front of translated mesh
//! shaders to launch their indirect draws itself (`victory-gpu`'s
//! `launch`, `VICTORY_MESH_LAUNCH`).
//!
//! One thread reads the title's record (three words: groups in x, y, z)
//! where the title's passes wrote it, bounds it as the host's clamp of
//! indirect arguments bounds a mesh record (`victory-gpu`'s `indirect.rs`),
//! charges the list's budget as that clamp does, and launches the mesh
//! groups. A mesh dispatch whose count the CPU knows gives it as a root
//! constant and is launched unbounded by the budget, as before:
//!
//! - `b0` (one root constant): the direct group count, or `0xffffffff` for
//!   a record read at `t0`;
//! - `t0` (a root SRV): the record;
//! - `u0` (a root UAV): the list's budget, its first word the work so far
//!   and the next four what the clamp notes there: the largest group count
//!   a record asked for, the groups asked in all, the records refused, the
//!   largest cost (read back by the host when the list has run).
//!
//! All three in [`super::LAUNCH_SPACE`]. The bounds, as the clamp's:
//! a record of more than 65,535 groups in x is a slot the title has not
//! filled, and runs empty; y and z are at most 1 (the console's mesh
//! dispatches are one-dimensional); a group costs 128 of the budget's 2^30;
//! a record that does not fit whole runs empty and, with `rest`, takes the
//! rest of the budget (`VICTORY_INDIRECT_REST`).
//!
//! Written with the translator's own DXIL writer, as the rectangle stage
//! is (`rect.rs`); its shape follows what DXC makes of the same HLSL
//! (stellarr-studio/kelvaroq's `launch.hlsl`, patch 0041, GPL-3.0-or-later):
//! an `as` program of one thread with a 4-byte payload it never fills, the
//! three bindings above, and one `DispatchMesh`.

use super::bitcode::{Attr, Bin, Cast, Term, pred};
use super::shader::{LAUNCH_SPACE, MESH_PAYLOAD_BYTES, Shader};

/// The root constant that has the stage read the record.
pub const LAUNCH_RECORD: u32 = u32::MAX;

/// The budget's words, as the clamp's (`victory-gpu`'s `indirect.rs`).
const BUDGET: u32 = 1 << 30;
/// The most groups in x a mesh record runs.
const MOST: u32 = 65_535;
/// Rounds of the budget's compare and swap before the stage gives up (only
/// a broken card loses that often).
const ROUNDS: u32 = 1 << 16;

/// The launch stage (a DXIL container). `rest`: a record that does not fit
/// takes what is left of the budget (`VICTORY_INDIRECT_REST`, on by
/// default).
pub fn launch_stage(rest: bool) -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([1, 1, 1]);
    s.amplification = Some(MESH_PAYLOAD_BYTES);
    s.root_space = LAUNCH_SPACE;
    s.root_cbv_bytes = 4;
    let (i1, i32t) = (s.t.i1, s.t.i32);
    let entry = s.entry;
    let constants = s.root_cbv_handle(0);
    let record = s.root_srv_handle(0);
    let budget = s.root_uav_handle(0);
    let iu = s.m.undef(i32t);
    let c = |s: &mut Shader, v: u32| s.m.i32(v);
    // DXIL's atomic operations: add 0, or 2, unsigned maximum 7.
    let (add, or, umax) = (c(&mut s, 0), c(&mut s, 2), c(&mut s, 7));
    let (zero, one) = (c(&mut s, 0), c(&mut s, 1));
    let umin = |s: &mut Shader, block: usize, a, b| s.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[a, b]);
    let atomic = |s: &mut Shader, block: usize, op, at: u32, v| {
        let at = s.m.i32(at);
        s.op(block, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[budget, op, at, iu, iu, v])
    };

    let direct_block = s.m.new_block();
    let record_block = s.m.new_block();
    let charge = s.m.new_block();
    let head = s.m.new_block();
    let attempt = s.m.new_block();
    let swap = s.m.new_block();
    let settle = s.m.new_block();
    let notes = s.m.new_block();
    let fitted = s.m.new_block();
    let join = s.m.new_block();

    // The direct count, or the sign to read the record.
    let cbuf = s.t.cbuf_ret;
    let row = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, cbuf, 59, &[constants, zero]);
    let direct = s.m.extract(entry, row, 0);
    let sign = c(&mut s, LAUNCH_RECORD);
    let is_direct = s.m.cmp(entry, pred::NE, direct, sign);
    s.m.terminate(entry, Term::CondBr(is_direct, direct_block, record_block));

    // Known on the CPU: the host's limit only.
    let most = c(&mut s, MOST);
    let direct_x = umin(&mut s, direct_block, direct, most);
    s.m.terminate(direct_block, Term::Br(join));

    // The record, bounded as the clamp bounds it.
    let ret = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
    let (mask, align) = (s.m.i8(7), c(&mut s, 4));
    let words = s.op(record_block, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[record, zero, iu, mask, align]);
    let [x, y, z] = [0, 1, 2].map(|i| s.m.extract(record_block, words, i));
    let unfilled = s.m.cmp(record_block, pred::IUGT, x, most);
    let gx = s.m.select(record_block, unfilled, zero, x);
    let y1 = umin(&mut s, record_block, y, one);
    let gy = s.m.select(record_block, unfilled, zero, y1);
    let z1 = umin(&mut s, record_block, z, one);
    let gz = s.m.select(record_block, unfilled, zero, z1);
    let xy = s.m.bin(record_block, Bin::Mul, gx, gy);
    let groups = s.m.bin(record_block, Bin::Mul, xy, gz);
    let per = c(&mut s, 128);
    let cost = s.m.bin(record_block, Bin::Mul, groups, per);
    // What the clamp notes of a mesh record: the largest count asked for
    // and the groups asked in all (at most 65,535 each here).
    atomic(&mut s, record_block, umax, 4, gx);
    atomic(&mut s, record_block, add, 8, gx);
    let costs = s.m.cmp(record_block, pred::NE, cost, zero);
    s.m.terminate(record_block, Term::CondBr(costs, charge, fitted));

    // The charge: from the budget's word as it is, a record that does not
    // fit whole runs empty and (`rest`) takes the rest.
    let first = atomic(&mut s, charge, or, 0, zero);
    s.m.terminate(charge, Term::Br(head));
    let before = s.m.phi(head, i32t);
    let round = s.m.phi(head, i32t);
    let full = c(&mut s, BUDGET);
    let open = s.m.cmp(head, pred::IULT, before, full);
    s.m.terminate(head, Term::CondBr(open, attempt, settle));
    let room = s.m.bin(attempt, Bin::Sub, full, before);
    let short = s.m.cmp(attempt, pred::IULT, room, cost);
    let charged = s.m.bin(attempt, Bin::Add, before, cost);
    let refused = if rest { full } else { before };
    let next = s.m.select(attempt, short, refused, charged);
    let unchanged = s.m.cmp(attempt, pred::EQ, next, before);
    s.m.terminate(attempt, Term::CondBr(unchanged, settle, swap));
    let at = c(&mut s, 0);
    let found = s.op(swap, "atomicCompareExchange.i32", Attr::NoUnwind, i32t, 79, &[budget, at, iu, iu, before, next]);
    let lost = s.m.cmp(swap, pred::NE, found, before);
    let round1 = s.m.bin(swap, Bin::Add, round, one);
    let limit = c(&mut s, ROUNDS);
    let more = s.m.cmp(swap, pred::IULT, round1, limit);
    let again = s.m.bin(swap, Bin::And, lost, more);
    s.m.terminate(swap, Term::CondBr(again, head, settle));
    s.m.set_phi(before, vec![(first, charge), (found, swap)]);
    s.m.set_phi(round, vec![(zero, charge), (round1, swap)]);

    // Whether it fitted, as the clamp decides it from the word it charged.
    let open = s.m.cmp(settle, pred::IULT, before, full);
    let room = s.m.bin(settle, Bin::Sub, full, before);
    let short = s.m.cmp(settle, pred::IULT, room, cost);
    let yes = s.m.bool(true);
    let whole = s.m.bin(settle, Bin::Xor, short, yes);
    let fit = s.m.bin(settle, Bin::And, open, whole);
    let no_fit = s.m.bin(settle, Bin::Xor, fit, yes);
    let large = c(&mut s, 1 << 22);
    let big = s.m.cmp(settle, pred::IUGE, cost, large);
    let told = s.m.bin(settle, Bin::Or, no_fit, big);
    s.m.terminate(settle, Term::CondBr(told, notes, fitted));
    // The clamp's notes: records refused, the largest cost there was.
    let refusals = s.m.cast(notes, Cast::ZExt, no_fit, i32t);
    atomic(&mut s, notes, add, 12, refusals);
    let biggest = s.m.select(notes, big, cost, zero);
    atomic(&mut s, notes, umax, 16, biggest);
    s.m.terminate(notes, Term::Br(fitted));

    let ok = s.m.phi(fitted, i1);
    s.m.set_phi(ok, vec![(yes, record_block), (fit, settle), (fit, notes)]);
    let [rx, ry, rz] = [gx, gy, gz].map(|g| s.m.select(fitted, ok, g, zero));
    s.m.terminate(fitted, Term::Br(join));

    let [jx, jy, jz] = [0; 3].map(|_| s.m.phi(join, i32t));
    s.m.set_phi(jx, vec![(direct_x, direct_block), (rx, fitted)]);
    s.m.set_phi(jy, vec![(one, direct_block), (ry, fitted)]);
    s.m.set_phi(jz, vec![(one, direct_block), (rz, fitted)]);
    // The payload every translated mesh shader declares and none reads.
    let payload_ty = s.m.named_struct("struct.Payload", vec![i32t; (MESH_PAYLOAD_BYTES / 4) as usize]);
    let payload = s.m.global("payload", payload_ty, 3);
    let void = s.t.void;
    s.op(join, "dispatchMesh.struct.Payload", Attr::NoUnwind, void, 173, &[jx, jy, jz, payload]);
    s.m.terminate(join, Term::Ret);
    s.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxbc::{Container, FourCC};

    /// An amplification program (14) of shader model 6.6, one thread, a
    /// payload of the bytes the mesh shaders declare, a constant buffer, a
    /// raw SRV and a raw UAV in the launch space; the validator, where
    /// there is one, accepts it.
    #[test]
    fn the_launch_stage_is_an_amplification_shader() {
        for rest in [true, false] {
            let code = launch_stage(rest);
            let c = Container::parse(&code).unwrap();
            assert_eq!(c.part(FourCC::DXIL).unwrap().data[..4], [0x66, 0, 14, 0]);
            let psv = c.part(FourCC::PSV0).unwrap().data;
            let info = &psv[4..52];
            // ASInfo: the payload; the stage; one thread.
            assert_eq!(info[0..4], MESH_PAYLOAD_BYTES.to_le_bytes());
            assert_eq!(info[24], 14);
            assert_eq!(info[36..48], [1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
            // Three bindings: CBV, raw SRV, raw UAV, all b/t/u0 of space 9.
            assert_eq!(psv[52..56], 3u32.to_le_bytes());
            let binding = |i: usize| -> Vec<u32> {
                (0..6).map(|k| u32::from_le_bytes(psv[60 + 24 * i + 4 * k..64 + 24 * i + 4 * k].try_into().unwrap())).collect()
            };
            assert_eq!(binding(0), [2, LAUNCH_SPACE, 0, 0, 13, 0]);
            assert_eq!(binding(1), [4, LAUNCH_SPACE, 0, 0, 11, 0]);
            assert_eq!(binding(2), [7, LAUNCH_SPACE, 0, 0, 11, 0]);
            #[cfg(windows)]
            if let Ok(mut v) = super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()) {
                v.validate(&mut code.clone()).unwrap();
            }
        }
        assert_ne!(launch_stage(true), launch_stage(false));
    }
}
