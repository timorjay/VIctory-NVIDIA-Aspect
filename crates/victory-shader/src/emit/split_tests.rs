//! Console wave64 compute programs on a host of 32-lane waves, checked by lowering alone (no
//! device): a `ds_bpermute_b32` that stays within its half, and LDS atomics in per-lane loops
//! ([`super::LdsOrder::looped`], `VICTORY_LDS_LOOP_ATOMICS`). A child of `lower.rs` (its
//! private analysis), kept apart for that file's size limit.

use super::{Lowered, Parts, lds_order, lower};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const V_LSHL_V1_2_V0: u32 = 0x3402_0082; // v_lshlrev_b32 v1, 2, v0
const S_WAITCNT_LGKM: u32 = 0xBF8C_C07F; // s_waitcnt lgkmcnt(0)
const S_BARRIER: u32 = 0xBF8A_0000;

/// `ds_add_u32 v1, v0 offset:{offset}`.
fn add(offset: u8) -> [u32; 2] {
    [0xD800_0000 | u32::from(offset), 0x0000_0001]
}
/// `ds_write_b32 v1, v0 offset:{offset}`.
fn write(offset: u8) -> [u32; 2] {
    [0xD834_0000 | u32::from(offset), 0x0000_0001]
}
/// `ds_read_b32 v2, v1 offset:{offset}`.
fn read(offset: u8) -> [u32; 2] {
    [0xD8D8_0000 | u32::from(offset), 0x0200_0001]
}

/// Root parameter `slot` in user SGPRs from `user_data` on.
fn root(root: RootType, user_data: u8, slot: u8) -> RootParam {
    RootParam {
        root,
        table_offset_dwords: 0,
        sgprs: if root == RootType::Descriptor { 2 } else { 1 },
        base_register: 0,
        user_data,
        slot,
    }
}

/// Lowers a console wave64 compute program of `threads` threads without LDS (the thread
/// index in v0, a raw UAV's descriptor loaded into s[8:11]) for a host whose waves have at
/// most `host_wave` lanes.
fn lower_wave64_group(body: &[u32], threads: u32, host_wave: u32) -> Result<Lowered, crate::ShaderError> {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202, // s_load_dwordx4 s[8:11], s[4:5], 0
        0xFA00_0000,
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let constants = RootParam {
        sgprs: 4,
        ..root(RootType::Constants, 0, 0)
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 256,
        layout: vec![constants, root(RootType::Table, 4, 1)],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1, // 5 user SGPRs, no LDS
            threads: [threads, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, true, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native).unwrap();
    let was = super::TEST_HOST_WAVE.replace(Some(host_wave));
    let r = lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    });
    super::TEST_HOST_WAVE.set(was);
    r
}

/// A wave64 `ds_bpermute_b32` stays within each 32-lane half (TaynanGT):
/// it no longer crosses halves, so a console wave of 64 runs in host waves of 32 without
/// an exchange (before, it was refused there: "a lane permute across two host waves"),
/// also next to code that does cross them (`v_readlane`, which takes the exchange), and
/// in one host wave of 64 as before.
#[test]
fn a_wave64_backward_permute_stays_within_its_half() {
    let permute = [
        0x4A04_00FF, 0x0000_4000, // v_add_nc_u32 v2, 0x4000, v0
        0x3602_009F, // v_and_b32 v1, 31, v0
        0x3402_0282, // v_lshlrev_b32 v1, 2, v1
        0x4A02_02FF, 0x0000_0103, // v_add_nc_u32 v1, 0x103, v1
        0xDACC_000C, 0x0300_0201, // ds_bpermute_b32 v3, v1, v2 offset:12
    ];
    let store = [
        0x340C_0082, // v_lshlrev_b32 v6, 2, v0
        0xE070_1000, 0x8002_0306, // buffer_store_dword v3, v6, s[8:11], 0 offen
    ];
    let alone: Vec<u32> = permute.iter().chain(&store).copied().collect();
    let on_32 = lower_wave64_group(&alone, 64, 32).unwrap();
    assert_eq!(on_32.wave_size, Some(32), "in host waves of 32");
    let on_64 = lower_wave64_group(&alone, 64, 64).unwrap();
    assert_eq!(on_64.wave_size, Some(64), "in one host wave of 64");
    // v_readlane_b32 s7, v0, 43; v_add_nc_u32 v3, s7, v3: the halves exchange
    let crossing: Vec<u32> = permute
        .iter()
        .chain(&[0xD760_0007, 256 | (128 + 43) << 9, 0x4A06_0607])
        .chain(&store)
        .copied()
        .collect();
    let with_readlane = lower_wave64_group(&crossing, 64, 32).unwrap();
    assert_eq!(with_readlane.wave_size, Some(32), "with an exchange");
}

/// A wave64 program whose lanes each add to LDS in a loop of their own: `before` first,
/// then v2 = (lane & 3) + 1 rounds of `ds_add_u32 v1, v0` (one block that closes its loop
/// on the lane's own bit), then `after`.
fn atomic_loop(before: &[[u32; 2]], after: &[[u32; 2]]) -> Vec<u32> {
    let mut words = vec![
        V_LSHL_V1_2_V0,
        0x3604_0083, // v_and_b32 v2, 3, v0
        0x4A04_0481, // v_add_nc_u32 v2, 1, v2
    ];
    words.extend(before.iter().flatten());
    words.push(0xBE8C_047E); // s_mov_b64 s[12:13], exec
    let head = words.len() as i32;
    words.extend(add(0));
    words.extend([
        0x4A04_04C1, // v_add_nc_u32 v2, -1, v2
        0x7D8A_0480, // v_cmp_ne_u32 vcc, 0, v2
        0x87FE_6A7E, // s_and_b64 exec, exec, vcc
    ]);
    // s_cbranch_execnz back to the add
    let back = (head - (words.len() as i32 + 1)) as i16 as u16;
    words.push(0xBF89_0000 | u32::from(back));
    words.push(0xBEFE_040C); // s_mov_b64 exec, s[12:13]
    words.extend(after.iter().flatten());
    words.push(S_ENDPGM);
    words
}

/// Which accesses [`lds_order`] finds in a loop that only atomics lead into, by name.
fn looped(words: &[u32]) -> Vec<&'static str> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let p = ir::build(&code, true, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let mut at: Vec<(usize, usize)> = lds_order(&p, &st, |_| true).looped.into_iter().collect();
    at.sort_unstable();
    at.iter().map(|&(b, i)| p.blocks[b].insts[i].name()).collect()
}

/// An LDS atomic in a loop is [`super::LdsOrder::looped`] when nothing but atomics leads
/// into the loop back to a waiting barrier (trustno1-coder/VIctory-NVIDIA 64d4931b): a
/// plain write or read before it without a barrier between keeps it ordered; one before
/// the title's barrier does not; what comes behind the loop does not count.
#[test]
fn lds_atomics_in_a_loop_only_atomics_lead_into_are_looped() {
    assert_eq!(looped(&atomic_loop(&[], &[])), ["ds_add_u32"]);
    assert_eq!(looped(&atomic_loop(&[add(4)], &[read(0)])), ["ds_add_u32"]);
    assert_eq!(looped(&atomic_loop(&[write(0)], &[])), Vec::<&str>::new());
    assert_eq!(looped(&atomic_loop(&[read(0)], &[])), Vec::<&str>::new());
    assert_eq!(looped(&atomic_loop(&[write(0), [S_WAITCNT_LGKM, S_BARRIER]], &[read(0)])), ["ds_add_u32"]);
    // straight-line atomics are not in a loop
    let (a, b) = (add(0), add(4));
    assert_eq!(looped(&[V_LSHL_V1_2_V0, a[0], a[1], b[0], b[1], S_ENDPGM]), Vec::<&str>::new());
}

/// The meetings of the host waves (wave64 in waves of 32, a group of 128) before the LDS
/// accesses of `words` made a fence alone as a loop's atomics, with
/// `VICTORY_LDS_LOOP_ATOMICS` as `on`.
fn loop_meetings(words: &[u32], on: bool) -> u32 {
    let mut all = vec![0xD8D4_0000, 0x0300_0000]; // ds_swizzle_b32 v3, v0
    all.extend_from_slice(words);
    let code: Vec<u8> = all.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1,
            threads: [128, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, true, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let wave = super::TEST_HOST_WAVE.replace(Some(32));
    let was_disjoint = super::TEST_DISJOINT.replace(Some(false));
    let was_lean = super::TEST_LEAN.replace(Some(false));
    let was_loop = super::TEST_LOOP_ATOMICS.replace(Some(on));
    let l = lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    });
    super::TEST_HOST_WAVE.set(wave);
    super::TEST_DISJOINT.set(was_disjoint);
    super::TEST_LEAN.set(was_lean);
    super::TEST_LOOP_ATOMICS.set(was_loop);
    let l = l.unwrap();
    assert_eq!(l.wave_size, Some(32), "split into host waves of 32");
    l.meetings_looped
}

/// The host waves of a console wave take a per-lane loop each on its own, so a meeting
/// before an LDS atomic inside it (a group barrier) would stand against one behind the
/// loop in a host wave that made fewer rounds: with `VICTORY_LDS_LOOP_ATOMICS` the
/// atomic gets a shared-memory fence alone (trustno1-coder/VIctory-NVIDIA 64d4931b, from
/// foxhound 9f8838b: `CS_SortRayTiles`' tiles lost on 32-lane waves). The read behind the
/// loop keeps its meeting.
#[test]
fn lds_atomics_in_a_loop_get_a_fence_not_a_meeting() {
    let words = atomic_loop(&[], &[read(0)]);
    assert_eq!(loop_meetings(&words, true), 1, "the loop's atomic");
    assert_eq!(loop_meetings(&words, false), 0, "off: it meets, as before");
    // A plain write leads into the loop: the atomic keeps its meeting.
    assert_eq!(loop_meetings(&atomic_loop(&[write(4)], &[read(0)]), true), 0);
}
