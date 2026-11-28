//! `VICTORY_WAVE64_PAIRED` (`bitcode::paired`): console wave64 compute programs a host of
//! 32-lane waves would refuse, translated with two console lanes a host lane. The programs
//! of stellarr-studio/kelvaroq patch 0052's tests (its `paired_tests.rs`), translated and
//! validated by `dxil.dll` when present; its readbacks on a card are not here.

use super::*;
use crate::native::{ComputeIo, ResourceType, RootParam, RootType, StageIo, UsedResource};

const S_ENDPGM: u32 = 0xBF81_0000;

/// A compute program of `threads` threads (the thread index in v0), wave64 if `wave64`,
/// with 4 root constants in s0..s3 and a raw UAV's descriptor in s[8:11], then `body`
/// (as `wave64_tests.rs` builds them).
fn native_of(body: &[u32], wave64: bool, threads: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 16,
        layout: vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
        ],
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
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [threads, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// With LDS of `threads` dwords at least.
fn with_lds(mut native: NativeProgram) -> NativeProgram {
    let StageIo::Cs(ref mut cs) = native.io else { unreachable!() };
    cs.rsrc2 |= 1 << 15;
    native
}

/// The program translated on a host of 32-lane waves (`paired`: with the switch's retry), and
/// its PSV0's least and most wave lanes and thread count.
fn emitted(native: &NativeProgram, paired: bool, host_wave: u32) -> Result<(HostShader, [u32; 3]), ShaderError> {
    let bytes = container::build(&[]);
    let c = crate::Container::parse(&bytes).unwrap();
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, native).unwrap();
    let was = lower::TEST_HOST_WAVE.replace(Some(host_wave));
    let shader = emit_with_paired(&c, native, &p, &st, &io, &res, paired);
    lower::TEST_HOST_WAVE.set(was);
    let shader = shader?;
    let c = crate::Container::parse(&shader.dxil).unwrap();
    let psv = c.part(FourCC::PSV0).unwrap().data;
    let bounds = [20, 24, 40].map(|at| u32::from_le_bytes(psv[at..at + 4].try_into().unwrap()));
    #[cfg(windows)]
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        v.validate(&mut shader.dxil.clone()).expect("DXIL validation");
    }
    Ok((shader, bounds))
}

/// LDS shared within a console wave in a lane branch: kept on 64-lane waves today, and on a
/// host of 32 the switch alone takes it to waves of 32 (32 host threads for the 64 console
/// ones). A host of 64 lanes never takes it.
#[test]
fn the_retry_takes_only_what_a_host_of_32_lanes_refuses() {
    let native = with_lds(native_of(
        &[
            0x3402_0082, // v_lshlrev_b32 v1, 2, v0
            0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
            0xBF86_0006, // s_cbranch_vccz to end
            0xD834_0000,
            0x0000_0001, // ds_write_b32 v1, v0
            0xD8D8_0000,
            0x0300_0001, // ds_read_b32 v3, v1
            0xE070_1000,
            0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0 offen
        ],
        true,
        64,
    ));
    let (today, bounds) = emitted(&native, false, 32).unwrap();
    if bounds != [64, 64, 64] {
        // This tree's own forms took it to waves of 32: nothing for the switch to do.
        let (again, _) = emitted(&native, true, 32).unwrap();
        assert_eq!(again, today, "a program not refused is translated as without the switch");
        return;
    }
    let (_, paired) = emitted(&native, true, 32).unwrap();
    assert_eq!(paired, [32, 32, 32]);
    let (wide, bounds) = emitted(&native, false, 64).unwrap();
    assert_eq!(bounds, [64, 64, 64]);
    assert_eq!(emitted(&native, true, 64).unwrap().0, wide);
}

/// Kelvaroq's programs: a wave OR inside a lane branch; LDS read across the console wave's
/// halves, with a lane read and a divergent store, in groups of one and two console waves; a
/// lane gather and a first active lane. Each is either translated by this tree for waves of
/// 32 already (and the same with the switch), or refused today and translated paired.
#[test]
fn kelvaroqs_programs_translate_paired_where_refused() {
    let mut reduction = vec![
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x2C0C_0081, // v_lshrrev_b32 v6, 1, v0
        0x340E_0B06, // v_lshlrev_b32 v7, v6, v5
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | 23, // s_cbranch_execz to the restore of EXEC
    ];
    reduction.extend_from_slice(&super::wave::WAVE_OR_V7_TO_S7);
    reduction.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C,          // s_mov_b64 exec, s[12:13]
    ]);
    let shared = |threads: u32| {
        with_lds(native_of(
            &[
                0x3402_0082, // v_lshlrev_b32 v1, 2, v0
                0xD834_0000,
                0x0000_0001,                                         // ds_write_b32 v1, v0
                0xBF8A_0000,                                         // s_barrier
                0x3A04_0000 | if threads == 64 { 160 } else { 192 }, // v_xor_b32 v2, partner bit, v0
                0x3404_0482,                                         // v_lshlrev_b32 v2, 2, v2
                0xD760_0007,
                256 | (128 + 43) << 9, // v_readlane_b32 s7, v0, 43
                0x7D88_0000,           // v_cmp_gt_u32 vcc, s0, v0
                0xBE8C_246A,           // s_and_saveexec_b64 s[12:13], vcc
                0xBF88_0005,           // s_cbranch_execz to the restore
                0xD8D8_0000,
                0x0300_0002, // ds_read_b32 v3, v2
                0x4A06_0607, // v_add_nc_u32 v3, s7, v3
                0xE070_1000,
                0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0 offen
                0xBEFE_040C, // s_mov_b64 exec, s[12:13]
            ],
            true,
            threads,
        ))
    };
    let gather = native_of(
        &[
            0x3402_0082, // v_lshlrev_b32 v1, 2, v0
            0x3A04_00A0, // v_xor_b32 v2, 32, v0
            0x3404_0482, // v_lshlrev_b32 v2, 2, v2
            0xDACC_0000,
            0x0300_0002, // ds_bpermute_b32 v3, v2, v0
            0x7D82_0000, // v_cmp_lt_u32 vcc, s0, v0
            0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
            0xBF88_0004, // s_cbranch_execz to restore
            0x7E0E_0500, // v_readfirstlane_b32 s7, v0
            0x4A06_0607, // v_add_nc_u32 v3, s7, v3
            0xE070_1000,
            0x8002_0301,
            0xBEFE_040C,
        ],
        true,
        64,
    );
    let mut paired = 0;
    for (name, native) in [("reduction", native_of(&reduction, true, 64)), ("shared 64", shared(64)), ("shared 128", shared(128)), ("gather", gather)] {
        let today = emitted(&native, false, 32);
        let with = emitted(&native, true, 32);
        match &today {
            Ok((shader, bounds)) if bounds[1] == 32 => {
                assert_eq!(&with.as_ref().unwrap().0, shader, "{name}: not refused today, so the same");
            }
            _ => {
                let (_, bounds) = with.unwrap_or_else(|e| panic!("{name}: refused today and not paired: {e}"));
                let StageIo::Cs(cs) = native.io else { unreachable!() };
                assert_eq!(bounds, [32, 32, cs.threads[0] / 2], "{name}");
                paired += 1;
            }
        }
    }
    eprintln!("{paired} of Kelvaroq's 4 programs refused today and translated paired");
}
