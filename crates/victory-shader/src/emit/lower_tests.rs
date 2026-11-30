//! Lowering tests of this file's private functions, a child module of
//! `lower.rs` kept apart for that file's size.

use super::{Lowered, Numeric, Parts, buffer_format, code_table_start, half_shift, lds_order, lower};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

/// A console wave64 program's allocation idiom with the first lane's reservation `atomic`
/// (two words; it adds v2, the wave's count, and returns the base in v4), then every lane
/// stores at base + its prefix.
fn reserving(atomic: [u32; 2]) -> ir::Program {
    let mut words = vec![
        0xBE8C_147E, // s_ff1_i32_b64 s12, exec
        0xD765_0001, 0x0001_007E, // v_mbcnt_lo_u32_b32 v1, exec_lo, 0
        0xD766_0001, 0x0002_027F, // v_mbcnt_hi_u32_b32 v1, exec_hi, v1
        0xBE8D_107E, // s_bcnt1_i32_b64 s13, exec
        0x7E04_020D, // v_mov_b32 v2, s13
        0x7E06_0280, // v_mov_b32 v3, 0
        0x7D84_000C, // v_cmp_eq_u32 vcc, s12, v0
        0xBE8E_246A, // s_and_saveexec_b64 s[14:15], vcc
    ];
    words.extend_from_slice(&atomic);
    words.extend_from_slice(&[
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0x7E20_0504, // v_readfirstlane_b32 s16, v4
        0x4A0A_0210, // v_add_nc_u32 v5, s16, v1
        0x340A_0A82, // v_lshlrev_b32 v5, 2, v5
        0xE070_1000, 0x8002_0005, // buffer_store_dword v0, v5, s[8:11], 0 offen
        S_ENDPGM,
    ]);
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    ir::build(&code, true, 256).unwrap()
}

/// The first lane's reservation on a counter in the group's shared memory
/// (`ds_add_rtn_u32`, as `CS_CollectTriangles_Meshlets` makes it) is the allocation idiom
/// [`super::wave_local`] takes, as one on a buffer is, but only with
/// `VICTORY_BVH_BUILDER=1` (nightmarecatt/VIctory-NVIDIA 28a451a8): without it the
/// program is refused as before.
#[test]
fn a_reservation_on_a_shared_memory_counter_is_wave_local_with_the_builder() {
    let on_lds = reserving([0xD880_0000, 0x0400_0203]); // ds_add_rtn_u32 v4, v3, v2
    assert!(on_lds.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == "ds_add_rtn_u32"));
    let st = structure::structure(&on_lds).unwrap();
    let was = super::super::TEST_BVH_BUILDER.replace(Some(false));
    assert!(super::wave_local(&on_lds, &st).is_err(), "refused without the builder");
    super::super::TEST_BVH_BUILDER.set(Some(true));
    assert_eq!(super::wave_local(&on_lds, &st), Ok(()));
    super::super::TEST_BVH_BUILDER.set(was);
}

/// A program's constant table starts after its instructions, unless a
/// load at a fixed offset reads below that (trustno1-coder/VIctory-NVIDIA
/// #1880's test).
#[test]
fn the_code_table_starts_after_the_instructions() {
    // s_nop 0, s_endpgm, then 1,000 dwords of constants.
    let mut words = vec![0xBF80_0000, S_ENDPGM];
    words.extend(0..1000u32);
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let p = ir::build(&code, false, 256).unwrap();
    let at = |offset: u32, dynamic: bool| resource::Address {
        param: resource::CODE,
        offset,
        dynamic: dynamic.then_some(ir::Value(0)),
    };
    let (computed, fixed_after, fixed_inside) = (at(0, true), at(12, false), at(4, false));
    // A load at a computed offset from the code's start: the table is
    // the constants only, not the whole program.
    assert_eq!(code_table_start(&p, &[&computed], 0), 8);
    assert_eq!(code_table_start(&p, &[&computed, &fixed_after], 0), 8);
    // A load at a fixed offset inside the instructions keeps the start.
    assert_eq!(code_table_start(&p, &[&computed, &fixed_inside], 0), 0);
    // Loads past the instructions only: from the lowest of them.
    assert_eq!(code_table_start(&p, &[&fixed_after], 12), 12);
}

#[test]
fn packed_pixel_inputs_find_their_second_row() {
    use super::super::container::SigElement;
    use super::half_input_partners;
    use crate::native::{PsInput, Usage};
    let entry = |row, row2, pack2| PsInput {
        usage: Usage::Generic,
        row,
        mask: 0xF,
        attr: row,
        flat: false,
        fp16: true,
        pack2,
        row2,
    };
    let element = |row| SigElement {
        name: "TEXCOORD".into(),
        index: row,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: true,
    };
    // Rows 0 and 3 pack and leave their second row out; 5 names its
    // own (6). Unnamed 16-bit rows: 1, 4, 6, 7.
    let io = StageIo::Ps {
        inputs: vec![entry(0, 0, true), entry(3, 3, true), entry(5, 6, true)],
        input_addr: 0,
        db_shader_control: 0,
        patches: vec![],
    };
    let sig: Vec<_> = [0, 1, 3, 4, 5, 6, 7].map(element).into();
    let p = half_input_partners(&io, &sig);
    assert_eq!(p.get(&0), Some(&1));
    assert_eq!(p.get(&3), Some(&4));
    assert_eq!(p.get(&5), None);
}

/// The packed pedestrian layouts of the title: an element
/// behind another one in its register follows in the first parameter
/// with a dword left, and is not a half of its register's row.
#[test]
fn packed_elements_behind_another_take_the_first_free_dword() {
    use super::super::container::SigElement;
    use super::packed_half;
    let element = |index, row, col, cols| SigElement {
        name: "TEXCOORD".into(),
        index,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col,
        cols,
        usage: 0,
        half: true,
    };
    // MS_VS_PedTransformPreSkinD_Packed 005fe88ec1bdc0c7 and its pixel
    // shader 93667197d3d05e1c: TEXCOORD6 is one value at register 4
    // column 3; parameter 3 (rows 6 and 7) carries it in dword 3.
    let sig = vec![
        element(1, 2, 0, 4),
        element(2, 3, 0, 4),
        element(4, 4, 0, 3),
        element(6, 4, 3, 1),
        element(3, 5, 0, 4),
        element(5, 6, 0, 4),
        element(7, 7, 0, 2),
        element(9, 9, 0, 3),
        element(11, 10, 0, 3),
        element(15, 12, 0, 4),
    ];
    let packs = [
        (2, Some(3)),
        (4, Some(5)),
        (6, Some(7)),
        (9, Some(10)),
        (12, None),
    ];
    let at = |a, h| packed_half(&sig, &packs, a, h);
    // Parameter 2: TEXCOORD4's three values, a zero half, TEXCOORD3.
    assert_eq!(at(4, 2), Some((4, 2)));
    assert_eq!(at(4, 3), None);
    assert_eq!(at(4, 4), Some((5, 0)));
    assert_eq!(at(4, 7), Some((5, 3)));
    // Parameter 3: TEXCOORD5, TEXCOORD7, then TEXCOORD6 alone.
    assert_eq!(at(6, 3), Some((6, 3)));
    assert_eq!(at(6, 5), Some((7, 1)));
    assert_eq!(at(6, 6), Some((4, 3)));
    assert_eq!(at(6, 7), None);
    // Parameters without such an element are as before.
    assert_eq!(at(9, 3), None);
    assert_eq!(at(9, 4), Some((10, 0)));
    assert_eq!(at(12, 3), Some((12, 3)));
    assert_eq!(at(12, 4), None);
    // The common layout (29805d23a495cdf8): TEXCOORD7 is two values at
    // register 1 columns 2-3; parameter 0 is TEXCOORD0, TEXCOORD1,
    // TEXCOORD7.
    let sig = vec![
        element(0, 1, 0, 2),
        element(7, 1, 2, 2),
        element(1, 2, 0, 4),
        element(2, 3, 0, 4),
        element(4, 4, 0, 3),
    ];
    let packs = [(3, Some(4)), (1, Some(2))];
    let at = |a, h| packed_half(&sig, &packs, a, h);
    assert_eq!(at(1, 1), Some((1, 1)));
    assert_eq!(at(1, 2), Some((2, 0)));
    assert_eq!(at(1, 5), Some((2, 3)));
    assert_eq!(at(1, 6), Some((1, 2)));
    assert_eq!(at(1, 7), Some((1, 3)));
    assert_eq!(at(3, 6), Some((4, 2)));
    assert_eq!(at(3, 7), None);
    // A row no element holds gives nothing, as before.
    assert_eq!(packed_half(&sig, &[(8, None)], 8, 0), None);
}

/// Whether a synthetic compute program translates with these input registers.
fn lowers(words: &[u32], rsrc2: u32) -> Result<(), crate::ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, false, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
    .map(|_| ())
}

/// LDS accesses past the program's 512 bytes (reads, writes, bytes,
/// read2, a returning atomic) lower with their in-bounds guard
/// (cxchhh's test).
#[test]
fn lds_past_the_allocation_lowers_guarded() {
    // DS `op` at v0 with `data` v1 into `vdst`, byte offset `offset`.
    let ds = |op: u32, vdst: u32, offset: u32| [0xD800_0000 | op << 18 | offset, vdst << 24 | 1 << 8];
    let mut words = vec![];
    for (op, vdst, offset) in [
        (0x0D, 0, 512),      // ds_write_b32 [v0 + 512], v1
        (0x36, 5, 0xFFFC),   // ds_read_b32 v5, [v0 + 65532]
        (0x39, 6, 600),      // ds_read_i8 v6, [v0 + 600]
        (0x1E, 0, 513),      // ds_write_b8 [v0 + 513], v1
        (0x37, 7, 200 << 8), // ds_read2_b32 v[7:8], [v0], [v0 + 800]
        (0x20, 9, 512),      // ds_add_rtn_u32 v9, [v0 + 512], v1
    ] {
        words.extend(ds(op, vdst, offset));
    }
    words.push(S_ENDPGM);
    lower_with(&words, vec![], vec![]).unwrap();
}

/// Lowers a compute program with the root parameters `layout` (in user
/// SGPRs from s0 on) and the used resources `used`.
fn lower_with(
    words: &[u32],
    layout: Vec<RootParam>,
    used: Vec<UsedResource>,
) -> Result<Lowered, crate::ShaderError> {
    lower_wave(words, layout, used, false)
}

/// [`lower_with`] in wave64 if `wave64`.
fn lower_wave(
    words: &[u32],
    layout: Vec<RootParam>,
    used: Vec<UsedResource>,
    wave64: bool,
) -> Result<Lowered, crate::ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let sgprs: u32 = layout.iter().map(|p| p.sgprs).sum();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 256,
        layout,
        used,
        io: StageIo::Cs(ComputeIo {
            // The layout's user SGPRs (at least two), 512 bytes of LDS.
            rsrc2: 1 << 15 | sgprs.max(2) << 1,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, wave64, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native).unwrap();
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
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

/// Lowers a one-thread compute program that copies four root constants
/// (s0..s3) into v1..v4, runs `body`, and stores v0 to a raw buffer from a
/// descriptor table, so the vector instructions in `body` have an effect.
fn lowers_valu(body: &[u32]) -> Result<(), crate::ShaderError> {
    lowered_valu(body).map(|_| ())
}

/// [`lowers_valu`], with what it lowered to.
fn lowered_valu(body: &[u32]) -> Result<Lowered, crate::ShaderError> {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202, // s_load_dwordx4 s[8:11], s[4:5], 0
        0xFA00_0000,
    ];
    // v_mov_b32 v1..v4, s0..s3
    words.extend((0..4u32).map(|i| 0x7E00_0200 | (i + 1) << 17 | i));
    words.extend_from_slice(body);
    words.extend_from_slice(&[
        0xE070_0000, // buffer_store_dword v0, off, s[8:11], 0
        0x8002_0000,
        S_ENDPGM,
    ]);
    let constants = RootParam {
        sgprs: 4,
        ..root(RootType::Constants, 0, 0)
    };
    let buffer = UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    lower_with(
        &words,
        vec![constants, root(RootType::Table, 4, 1)],
        vec![buffer],
    )
}

/// `v_fmac_f32` in the VOP3 encoding applies abs[2] and neg[2] to its
/// accumulator (TaynanGT): with either modifier the
/// program lowers to something other than the plain multiply-add, and
/// the two differ from each other (before, both were left out).
#[test]
fn v_fmac_f32_takes_the_accumulator_modifiers() {
    let fmac = |abs: u32, neg: u32| {
        let body = [
            0x7E0A_0303, // v_mov_b32 v5, v3
            // v_fmac_f32 v5, v1, v2 (VOP3; the modifiers' bit 2 is the accumulator's)
            0xD52B_0005 | abs << 8,
            0x101 | 0x102 << 9 | neg << 29,
            0x7E00_0305, // v_mov_b32 v0, v5
        ];
        lowered_valu(&body).unwrap().dxil
    };
    let plain = fmac(0, 0);
    let (abs, neg, both) = (fmac(4, 0), fmac(0, 4), fmac(4, 4));
    assert_ne!(abs, plain, "abs[2]");
    assert_ne!(neg, plain, "neg[2]");
    assert_ne!(abs, neg);
    assert_ne!(both, abs);
    assert_ne!(both, neg);
    // A modifier on a multiplicand is no accumulator's.
    assert_ne!(fmac(1, 0), abs);
    assert_ne!(fmac(0, 1), neg);
}

#[test]
fn the_24_bit_multiplies_lower_both_halves() {
    // VOP2 `op v0, v1, v2`: v_mul_i32_i24 and v_mul_u32_u24 (the low
    // dword) and v_mul_hi_i32_i24 and v_mul_hi_u32_u24 (the high one).
    for op in [0x09u32, 0x0A, 0x0B, 0x0C] {
        let word = op << 25 | 2 << 9 | 0x101;
        lowers_valu(&[word]).unwrap_or_else(|e| panic!("VOP2 {op:#x}: {e}"));
    }
}

#[test]
fn buffer_cache_invalidations_lower_as_no_ops() {
    // MUBUF opcode 0x071/0x072 with no data operand: the title asks the
    // host to invalidate its cached view of a buffer.
    assert!(lowers(&[0xE1C4_0000, 0, S_ENDPGM], 0).is_ok(), "buffer_gl0_inv");
    assert!(lowers(&[0xE1C8_0000, 0, S_ENDPGM], 0).is_ok(), "buffer_gl1_inv");
}

#[test]
fn sums_of_absolute_differences_lower() {
    // VOP3 `op v0, v1, v2, v3`: v_sad_u8, v_sad_hi_u8, v_sad_u16,
    // v_sad_u32 and v_msad_u8.
    for op in [0x15Au32, 0x15B, 0x15C, 0x15D, 0x171] {
        let words = [0xD400_0000 | op << 16, 0x101 | 0x102 << 9 | 0x103 << 18];
        lowers_valu(&words).unwrap_or_else(|e| panic!("VOP3 {op:#x}: {e}"));
    }
}

#[test]
fn a_scalar_carry_chain_reaches_the_select() {
    // The high dword of a 64-bit add or subtract, then a select on the
    // carry (borrow) the high half leaves in SCC, and a branch on it
    // (only code with an effect needs its operands).
    let add = [
        0xBE80_03C1, // s_mov_b32 s0, -1
        0xBE81_0380, // s_mov_b32 s1, 0
        0x8000_8100, // s_add_u32 s0, s0, 1
        0x8201_8001, // s_addc_u32 s1, s1, 0
        0x8502_0001, // s_cselect_b32 s2, s1, s0
        0xBF07_8002, // s_cmp_lg_u32 s2, 0
        0xBF85_0001, // s_cbranch_scc1 -> s_endpgm
        0xBE83_0380, // s_mov_b32 s3, 0
        S_ENDPGM,
    ];
    let sub = [
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0380, // s_mov_b32 s1, 0
        0x8080_8100, // s_sub_u32 s0, s0, 1
        0x8281_8001, // s_subb_u32 s1, s1, 0
        0x8502_0001, // s_cselect_b32 s2, s1, s0
        0xBF07_8002, // s_cmp_lg_u32 s2, 0
        0xBF85_0001, // s_cbranch_scc1 -> s_endpgm
        0xBE83_0380, // s_mov_b32 s3, 0
        S_ENDPGM,
    ];

    for words in [add, sub] {
        lowers(&words, 0).unwrap();
    }
}

fn perm_features(selector: u32) -> u64 {
    // Synthetic compute shader:
    // v0 is the thread ID and can supply a dynamic selector.
    // Store the result in LDS to keep the permutation live.
    let words = [
        0x7E02_02FFu32,
        0x817F_34AB,
        0x7E04_02FF,
        0xFE01_56CD,
        0xD744_0003,
        257 | (258 << 9) | (selector << 18),
        0x3408_0082,
        0xD834_0000,
        0x0000_0304,
        S_ENDPGM,
    ];

    let code: Vec<u8> = words.iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();

    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15,
            threads: [64, 1, 1],
        }),
        code,
    };

    let p = ir::build(&native.code, false, 256).unwrap();

    assert!(p.blocks.iter()
        .flat_map(|b| &b.insts)
        .any(|i| i.name() == "v_perm_b32"));

    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();

    let io = io::raise(&p, &native).unwrap();

    let emitted = lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    }).unwrap();

    let container =
        crate::Container::parse(&emitted.dxil).unwrap();

    let features =
        container.part(crate::FourCC::SFI0).unwrap();

    u64::from_le_bytes(features.data.try_into().unwrap())
}

#[test]
fn perm_constant_selector_needs_no_int64() {
    assert_eq!(perm_features(128) & 0x8000, 0);
}

#[test]
fn perm_dynamic_selector_needs_no_int64() {
    assert_eq!(
        perm_features(256) & 0x8000,
        0,
        "dynamic v_perm_b32 must not require INT64"
    );
}

#[test]
fn a_descriptor_selected_by_scc_picks_its_heap_index() {
    // Two buffer descriptors loaded from the table at s0, one picked by
    // a root constant (s1) with s_cselect_b64 per half, and loaded
    // through by index and stored to LDS so the load is needed.
    let words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], null
        0xF408_0302,
        0xFA00_0010, // s_load_dwordx4 s[12:15], s[4:5], 0x10
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0x8590_0C08, // s_cselect_b64 s[16:17], s[8:9], s[12:13]
        0x8592_0E0A, // s_cselect_b64 s[18:19], s[10:11], s[14:15]
        0xE030_2000,
        0x8004_0100, // buffer_load_dword v1, v0, s[16:19], 0 idxen
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    let layout = || vec![root(RootType::Table, 0, 0), root(RootType::Constants, 1, 1)];
    // Both are structured buffers of dwords in the table's range.
    let used = || {
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }]
    };
    lower_with(&words, layout(), used()).unwrap();
}

/// Tables of 2D textures at s0 and samplers at s1.
fn texture_tables() -> (Vec<RootParam>, Vec<UsedResource>) {
    let range = |kind, user_data, slot| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: if kind == ResourceType::Sampler { 4 } else { 8 },
        user_data,
        slot,
    };
    (
        vec![root(RootType::Table, 0, 0), root(RootType::Table, 1, 1)],
        vec![
            range(ResourceType::Srv, 0, 0),
            range(ResourceType::Sampler, 1, 1),
        ],
    )
}

#[test]
fn waterfall_loops_over_per_lane_descriptors_sample_with_each_lanes_own() {
    use crate::resource::tests::{
        WATERFALL_FETCHED_WAVE32, WATERFALL_FETCHED_WAVE64, WATERFALL_PICKED_WAVE32,
    };
    for (words, wave64) in [
        (WATERFALL_FETCHED_WAVE32, false),
        (WATERFALL_FETCHED_WAVE64, true),
        (WATERFALL_PICKED_WAVE32, false),
    ] {
        let (layout, used) = texture_tables();
        let l = lower_wave(words, layout, used, wave64).unwrap();
        // The loop's reads of the first lane became each lane's own
        // dwords: no wave operation is left.
        assert_eq!(l.nonuniform_handles, 1);
        assert!(!l.wave_ops);
    }
}

/// [`texture_tables`] with a raw buffer UAV at dword 16 of the first.
pub(crate) fn texture_and_uav_tables() -> (Vec<RootParam>, Vec<UsedResource>) {
    let (layout, mut used) = texture_tables();
    used.push(UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 16,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 0,
        slot: 0,
    });
    (layout, used)
}

#[test]
fn waterfall_loops_over_descriptors_joined_per_lane_sample_with_each_lanes_own() {
    use crate::resource::tests::{WATERFALL_JOINED_MIXED_WAVE32, WATERFALL_JOINED_WAVE32};
    for words in [WATERFALL_JOINED_WAVE32, WATERFALL_JOINED_MIXED_WAVE32] {
        let (layout, used) = texture_and_uav_tables();
        let l = lower_wave(words, layout, used, false).unwrap();
        // One image handle, from the join's per-lane heap index.
        assert_eq!(l.nonuniform_handles, 1);
        assert!(!l.wave_ops);
    }
}

#[test]
fn scalar_bit_tests_lower() {
    // Each tests one bit of a constant into SCC and branches on it (only
    // code with an effect needs its operands).
    let tail = [
        0xBF85_0001, // s_cbranch_scc1 -> s_endpgm
        0xBE84_0380, // s_mov_b32 s4, 0
        S_ENDPGM,
    ];
    let bit_tests: [&[u32]; 4] = [
        &[0xBE81_0387, 0xBF0C_8301], // s_mov_b32 s1, 7; s_bitcmp0_b32 s1, 3
        &[0xBE81_0387, 0xBF0D_8301], // s_mov_b32 s1, 7; s_bitcmp1_b32 s1, 3
        &[
            0xBE80_0387, // s_mov_b32 s0, 7
            0xBE81_0380, // s_mov_b32 s1, 0
            0xBF0E_8300, // s_bitcmp0_b64 s[0:1], 3
        ],
        &[
            0xBE80_0387, // s_mov_b32 s0, 7
            0xBE81_0380, // s_mov_b32 s1, 0
            0xBF0F_8300, // s_bitcmp1_b64 s[0:1], 3
        ],
    ];
    for head in bit_tests {
        let words: Vec<u32> = head.iter().chain(&tail).copied().collect();
        lowers(&words, 0).unwrap();
    }
}

/// `s_min_*` / `s_max_*` hand SCC on as whether the first source won
/// (`VICTORY_SCALAR_MINMAX_SCC`, tshadofr/Leila 0011): an `s_cselect`
/// after one reads that compare, so the code differs from the switch
/// off (SCC whether the result is nonzero, as before), and both lower.
/// (What SCC holds is checked on the card in `valu_tests`.)
#[test]
fn scalar_min_max_hand_on_their_compare_as_scc() {
    for op in 6..=9u32 {
        // s_min_i32, s_min_u32, s_max_i32, s_max_u32 s2, s0, s1
        let minmax = 0x8000_0000 | op << 23 | 2 << 16 | 1 << 8;
        let body = [
            minmax,
            0x8503_8081, // s_cselect_b32 s3, 1, 0
            0x7E00_0203, // v_mov_b32 v0, s3
        ];
        let lowered = |on: bool| {
            let before = super::TEST_MINMAX_SCC.replace(Some(on));
            let l = lowered_valu(&body);
            super::TEST_MINMAX_SCC.set(before);
            l.unwrap_or_else(|e| panic!("op {op}, on {on}: {e}")).dxil
        };
        assert_ne!(lowered(true), lowered(false), "op {op}");
    }
}

#[test]
#[ignore = "ours marks joins read through joins only with VICTORY_STRICT_JOINS (40 programs stop otherwise)"]
fn a_missing_value_stays_missing_through_two_live_joins() {
    let mut words = [
        0xF490_0180,
        0,           // s_memtime s[6:7]
        0xBF06_8000, // s_cmp_eq_u32 s0, 0 (s0 = group id X)
        0xBF85_0001, // skip the first overwrite
        0xBE86_0380, // s_mov_b32 s6, 0
        0xBF06_8101, // s_cmp_eq_u32 s1, 1 (s1 = group id Y)
        0xBF85_0001, // skip the second overwrite
        0xBE86_0381, // s_mov_b32 s6, 1
        0xBF07_8006, // s_cmp_lg_u32 s6, 0
        0xBF85_0001, // use the result to branch
        0xBE83_0380,
        S_ENDPGM,
    ];
    let group_ids_xy = 3 << 7;
    // Compare to a direct read so future timestamp support works in both cases.
    let refusal = |code: &[u32]| match lowers(code, group_ids_xy) {
        Ok(()) => None,
        Err(crate::ShaderError::Unsupported { what, .. }) => Some(what),
        Err(error) => panic!("{error}"),
    };
    let direct = [&words[..2], &words[8..]].concat();
    assert_eq!(refusal(&words), refusal(&direct));
    words[8] = 0xBF07_8000; // read the group id instead; the timestamp is dead
    lowers(&words, group_ids_xy).expect("dead timestamp");
}

#[test]
fn buffer_formats_by_number() {
    // The numbers the disassembler names 8_8_8_8_UNORM, 16_16_SNORM,
    // 2_10_10_10_UNORM, 16_FLOAT, 32_32_32_32_FLOAT.
    assert_eq!(buffer_format(56), Some((&[8, 8, 8, 8][..], Numeric::Unorm)));
    assert_eq!(buffer_format(24), Some((&[16, 16][..], Numeric::Snorm)));
    assert_eq!(
        buffer_format(50),
        Some((&[10, 10, 10, 2][..], Numeric::Unorm))
    );
    assert_eq!(buffer_format(13), Some((&[16][..], Numeric::Float)));
    assert_eq!(
        buffer_format(77),
        Some((&[32, 32, 32, 32][..], Numeric::Float))
    );
    // Invalid, past the table.
    assert_eq!(buffer_format(0), None);
    assert_eq!(buffer_format(78), None);
}

#[test]
fn packed_buffer_formats_by_number() {
    // LLVM's `UfmtGFX10`: 10_11_11 is 30-36, 11_11_10 37-43,
    // 10_10_10_2 44-49. Channels from the lowest bits: R11G11B10_FLOAT
    // is 10_11_11 (Mesa), 10_10_10_2 has the 2-bit channel first.
    assert_eq!(buffer_format(30), Some((&[11, 11, 10][..], Numeric::Unorm)));
    assert_eq!(buffer_format(36), Some((&[11, 11, 10][..], Numeric::Float)));
    assert_eq!(buffer_format(37), Some((&[10, 11, 11][..], Numeric::Unorm)));
    assert_eq!(buffer_format(43), Some((&[10, 11, 11][..], Numeric::Float)));
    assert_eq!(
        buffer_format(44),
        Some((&[2, 10, 10, 10][..], Numeric::Unorm))
    );
    assert_eq!(
        buffer_format(45),
        Some((&[2, 10, 10, 10][..], Numeric::Snorm))
    );
    assert_eq!(
        buffer_format(46),
        Some((&[2, 10, 10, 10][..], Numeric::Uscaled))
    );
    assert_eq!(
        buffer_format(47),
        Some((&[2, 10, 10, 10][..], Numeric::Sscaled))
    );
    assert_eq!(
        buffer_format(48),
        Some((&[2, 10, 10, 10][..], Numeric::Uint))
    );
    assert_eq!(
        buffer_format(49),
        Some((&[2, 10, 10, 10][..], Numeric::Sint))
    );
}

/// A half's value (sign, 5-bit exponent biased 15, 10-bit mantissa), as
/// `legacyF16ToF32` widens it.
fn half(h: u32) -> f32 {
    let (s, e, m) = ((h >> 15) & 1, (h >> 10) & 31, h & 1023);
    let v = match e {
        0 => m as f32 * 2f32.powi(-24),
        31 if m == 0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1024 + m) as f32 * 2f32.powi(e as i32 - 25),
    };
    if s == 1 { -v } else { v }
}

#[test]
fn small_floats_widen_as_halves() {
    // Unsigned 11- and 10-bit floats: a 5-bit exponent biased 15 over a
    // 6- or 5-bit mantissa, no sign; values from the D3D/GL spec.
    let f11 = |x: u32| half(x << half_shift(11));
    let f10 = |x: u32| half(x << half_shift(10));
    assert_eq!(f11(0), 0.0);
    assert_eq!(f11(0x001), 2f32.powi(-20)); // smallest denormal
    assert_eq!(f11(0x03F), 63.0 * 2f32.powi(-20)); // largest denormal
    assert_eq!(f11(0x040), 2f32.powi(-14)); // smallest normal
    assert_eq!(f11(0x3C0), 1.0);
    assert_eq!(f11(0x3E0), 1.5);
    assert_eq!(f11(0x7BF), 65024.0); // largest
    assert_eq!(f11(0x7C0), f32::INFINITY);
    assert!(f11(0x7C1).is_nan());
    assert_eq!(f10(0x001), 2f32.powi(-19));
    assert_eq!(f10(0x020), 2f32.powi(-14));
    assert_eq!(f10(0x1E0), 1.0);
    assert_eq!(f10(0x3DF), 64512.0);
    assert_eq!(f10(0x3E0), f32::INFINITY);
    assert!(f10(0x3FF).is_nan());
    // A 16-bit float is a half already, sign included.
    assert_eq!(half(0xBC00 << half_shift(16)), -1.0);
}

/// How many of the host waves' meetings before LDS accesses
/// `VICTORY_DISJOINT_BARRIERS` (`on`) leaves out of `words`, a wave64
/// compute program of 64 threads with 512 bytes of LDS run as two host
/// waves of 32.
fn meetings_left_out(words: &[u32], on: bool) -> u32 {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1,
            threads: [64, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, true, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let wave = super::TEST_HOST_WAVE.replace(Some(32));
    let disjoint = super::TEST_DISJOINT.replace(Some(on));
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
    super::TEST_DISJOINT.set(disjoint);
    let l = l.unwrap();
    assert_eq!(l.wave_size, Some(32), "split into host waves of 32");
    l.meetings_left_out
}

const V_MOV_V1_0: u32 = 0x7E02_0280; // v_mov_b32 v1, 0
const V_LSHL_V1_3_V0: u32 = 0x3402_0083; // v_lshlrev_b32 v1, 3, v0
/// `ds_write_b32 v1, v0 offset:{offset}`.
fn write(offset: u8) -> [u32; 2] {
    [0xD834_0000 | u32::from(offset), 0x0000_0001]
}
/// `ds_read_b32 v2, v1 offset:{offset}`.
fn read(offset: u8) -> [u32; 2] {
    [0xD8D8_0000 | u32::from(offset), 0x0200_0001]
}
fn program(address: u32, parts: &[[u32; 2]]) -> Vec<u32> {
    let mut w = vec![address];
    w.extend(parts.iter().flatten());
    w.push(S_ENDPGM);
    w
}

#[test]
fn meetings_between_writes_of_other_constant_slots_are_left_out() {
    let words = program(V_MOV_V1_0, &[write(0), write(4), write(8)]);
    assert_eq!(meetings_left_out(&words, false), 0);
    // (Counted for the run's line too; other tests may add to it meanwhile.)
    let before = crate::emit::switch_counts()[crate::emit::DISJOINT];
    assert_eq!(meetings_left_out(&words, true), 2);
    assert!(crate::emit::switch_counts()[crate::emit::DISJOINT] >= before + 2);
    // The same slot again: its meeting stays.
    let words = program(V_MOV_V1_0, &[write(0), write(4), write(0)]);
    assert_eq!(meetings_left_out(&words, true), 1);
}

#[test]
fn meetings_between_writes_of_other_residues_of_a_stride_are_left_out() {
    // Lane n writes bytes 8n and 8n + 4: no lane's bytes are another's.
    let words = program(V_LSHL_V1_3_V0, &[write(0), write(4)]);
    assert_eq!(meetings_left_out(&words, false), 0);
    assert_eq!(meetings_left_out(&words, true), 1);
    // Byte 8n + 8 is lane n + 1's 8(n + 1).
    let words = program(V_LSHL_V1_3_V0, &[write(0), write(8)]);
    assert_eq!(meetings_left_out(&words, true), 0);
}

#[test]
fn meetings_around_reads_stay_but_between_reads() {
    // A read after a write and a write after a read keep theirs; a read
    // after a read does not need one.
    let words = program(V_MOV_V1_0, &[write(0), read(4), read(8), write(12)]);
    assert_eq!(meetings_left_out(&words, false), 0);
    assert_eq!(meetings_left_out(&words, true), 1);
    // Right after the title's own s_barrier, the first access needs none.
    let words = program(V_MOV_V1_0, &[[0xBF8A_0000, 0xBF80_0000], write(0)]); // s_barrier, s_nop 0
    assert_eq!(meetings_left_out(&words, true), 1);
}

/// The host waves' meetings before LDS accesses left out of `words` (after a
/// `ds_swizzle_b32`, which makes it a program of console lanes), a wave64 compute program
/// of 128 threads (two console waves) with 512 bytes of LDS run as host waves of 32, with
/// `VICTORY_DISJOINT_BARRIERS` (`disjoint`) and `VICTORY_WAVE_MEETINGS_LEAN` (`lean`):
/// (left out by `disjoint.rs`, left out as their order does not count).
fn meetings_left_out_lean(words: &[u32], disjoint: bool, lean: bool) -> (u32, u32) {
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
    let was_disjoint = super::TEST_DISJOINT.replace(Some(disjoint));
    let was_lean = super::TEST_LEAN.replace(Some(lean));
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
    let l = l.unwrap();
    assert_eq!(l.wave_size, Some(32), "split into host waves of 32");
    (l.meetings_left_out, l.meetings_unordered)
}

const V_LSHL_V1_2_V0: u32 = 0x3402_0082; // v_lshlrev_b32 v1, 2, v0
const S_WAITCNT_LGKM: u32 = 0xBF8C_C07F; // s_waitcnt lgkmcnt(0)
const S_BARRIER: u32 = 0xBF8A_0000;
/// `ds_add_u32 v1, v0 offset:{offset}`.
fn add(offset: u8) -> [u32; 2] {
    [0xD800_0000 | u32::from(offset), 0x0000_0001]
}

/// After the title's barrier the lanes only read what was written before it and add with
/// atomics: those accesses need no meeting (trustno1-coder/VIctory-NVIDIA 89cfae29's
/// test); before it a lane writes its dword and reads it back, and those keep theirs.
#[test]
fn lds_accesses_after_the_last_plain_write_need_no_meeting() {
    let words = program(
        V_LSHL_V1_2_V0,
        &[write(0), read(0), [S_WAITCNT_LGKM, S_BARRIER], read(4), add(0)],
    );
    assert_eq!(meetings_left_out_lean(&words, false, false), (0, 0));
    assert_eq!(meetings_left_out_lean(&words, false, true), (0, 2));
    // `disjoint.rs` alone leaves out one of them (the first access after the barrier);
    // with both, the meeting both leave out is counted once, as left out for its order.
    assert_eq!(meetings_left_out_lean(&words, true, false), (1, 0));
    assert_eq!(meetings_left_out_lean(&words, true, true), (0, 2));
    // A plain write after the barrier: everything there keeps its meeting; the lone
    // write before it does not need one.
    let words = program(
        V_LSHL_V1_2_V0,
        &[write(0), [S_WAITCNT_LGKM, S_BARRIER], read(4), add(0), write(8)],
    );
    assert_eq!(meetings_left_out_lean(&words, false, false), (0, 0));
    assert_eq!(meetings_left_out_lean(&words, false, true), (0, 1));
    // Only atomics and reads in the whole program: none. `disjoint.rs` keeps every one
    // (a read after an atomic, an atomic after a read, addresses it cannot follow): with
    // both on, it gives way.
    let words = program(V_LSHL_V1_2_V0, &[add(0), read(0), add(4)]);
    assert_eq!(meetings_left_out_lean(&words, false, true), (0, 3));
    assert_eq!(meetings_left_out_lean(&words, true, false), (0, 0));
    assert_eq!(meetings_left_out_lean(&words, true, true), (0, 3));
}

/// Which accesses [`lds_order`] finds unordered, by the instruction's name in program
/// order, for the wave64 program `words`, with the title's barriers waiting or not.
fn unordered(words: &[u32], waits: bool) -> Vec<&'static str> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let p = ir::build(&code, true, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let set = lds_order(&p, &st, |_| waits).unordered;
    let mut at: Vec<(usize, usize)> = set.into_iter().collect();
    at.sort_unstable();
    at.iter().map(|&(b, i)| p.blocks[b].insts[i].name()).collect()
}

#[test]
fn lds_order_is_cut_only_at_barriers_that_wait() {
    let words = program(V_LSHL_V1_2_V0, &[write(0), [S_WAITCNT_LGKM, S_BARRIER], read(4), add(0)]);
    // (the write alone before the barrier too)
    assert_eq!(unordered(&words, true), ["ds_write_b32", "ds_read_b32", "ds_add_u32"]);
    // A barrier without the wait (a block not every lane runs, `VICTORY_GROUP_SYNC`)
    // orders nothing: the write before it is near the others.
    assert_eq!(unordered(&words, false), Vec::<&str>::new());
    // A lone write between barriers needs none; two do.
    let words = program(V_LSHL_V1_2_V0, &[[S_WAITCNT_LGKM, S_BARRIER], write(0), [S_WAITCNT_LGKM, S_BARRIER]]);
    assert_eq!(unordered(&words, true), ["ds_write_b32"]);
    let words = program(V_LSHL_V1_2_V0, &[write(0), write(4)]);
    assert_eq!(unordered(&words, true), Vec::<&str>::new());
}

#[test]
fn lds_order_follows_a_loop_around_its_barrier() {
    // loop: ds_read_b32; s_barrier; ds_write_b32; s_cbranch_scc0 loop: the next pass's read
    // follows this pass's write without a barrier between.
    let mut words = vec![V_LSHL_V1_2_V0];
    words.extend(read(0));
    words.extend([S_WAITCNT_LGKM, S_BARRIER]);
    words.extend(write(0));
    // s_cbranch_scc0 back to the read (word 1): simm16 = 1 - (its own word + 1)
    let back = (1 - (words.len() as i32 + 1)) as i16 as u16;
    words.push(0xBF84_0000 | u32::from(back));
    words.push(S_ENDPGM);
    assert_eq!(unordered(&words, true), Vec::<&str>::new());
}
