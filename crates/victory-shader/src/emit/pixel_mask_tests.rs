//! Pixel programs translated for the console's sample mask (part 3's P9, [`with_pixel_mask`]):
//! which pixels of a quad a mask keeps, what the masked translation reads and declares, and
//! (on the card and on WARP) that it draws only those pixels when linked to a vertex program
//! that writes the position before or after its attribute. After the tests of
//! another fork (GPL-3.0) for trustno1-coder/VIctory-NVIDIA 0938dd9 (GPL-3.0).

use super::container::{self, SigElement};
use super::*;
use crate::native::{PsInput, StageIo, Usage};

/// `SPI_PS_INPUT_ADDR` bits: PERSP_CENTER, and POS_X_FLOAT and POS_Y_FLOAT.
const PERSP_CENTER: u32 = 1 << 1;
const POSITION_XY: u32 = 1 << 8 | 1 << 9;
const S_ENDPGM: u32 = 0xBF81_0000;
/// TEXCOORD0.x interpolated at the perspective centre (attr 0) into v2, exported to mrt0.
const ATTRIBUTE_TO_MRT0: [u32; 5] = [0xC808_0000, 0xC809_0001, 0xF800_180F, 0x0202_0202, S_ENDPGM];

fn element(name: &str, kind: u8, row: u32) -> SigElement {
    SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    }
}

fn validate(shader: &HostShader) {
    #[cfg(windows)]
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        v.validate(&mut shader.dxil.clone()).unwrap();
    }
    let _ = shader;
}

/// The pixel program [`ATTRIBUTE_TO_MRT0`] with the console input signature `inputs` (its
/// attribute in row `attribute_row`), translated plain or in the masked form `mask`: whether
/// it declares the early depth test, and the translation.
fn translate_ps(
    inputs: &[SigElement],
    attribute_row: u8,
    input_addr: u32,
    db_shader_control: u32,
    mask: Option<PixelMask>,
) -> Result<(bool, HostShader), ShaderError> {
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 4,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![PsInput {
                usage: Usage::Generic,
                row: attribute_row,
                mask: 0b1111,
                attr: 0,
                flat: false,
                fp16: false,
                pack2: false,
                row2: 0,
            }],
            input_addr,
            db_shader_control,
            patches: vec![],
        },
        code: ATTRIBUTE_TO_MRT0.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let target = SigElement { usage: 15, ..element("SV_Target", 16, 0) };
    let isg1 = container::signature(inputs, true);
    let osg1 = container::signature(&[target], false);
    let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
    let c = Container::parse(&bytes).unwrap();
    let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let run = || -> Result<(bool, HostShader), ShaderError> {
        let parts = lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: signature(c.part(FourCC::ISG1).unwrap().data).unwrap(),
            outputs: signature(c.part(FourCC::OSG1).unwrap().data).unwrap(),
            prims: vec![],
            mesh_stride: 0,
        };
        let early = lower::lower(&parts)?.early_depth;
        Ok((early, emit(&c, &native, &p, &st, &io, &res)?))
    };
    let out = match mask {
        Some(mask) => with_pixel_mask(mask, run),
        None => run(),
    };
    assert!(lower::pixel_mask::pixel_mask_form().is_none(), "the thread's choice goes back");
    if let Ok((_, ps)) = &out {
        validate(ps);
    }
    out
}

/// The place in its quad the masked program computes from a pixel's centre, and the pixels of
/// the console's sample masks the host gives it: complementary masks keep complementary
/// pixels; a mask that keeps every pixel's sample 0 is none.
#[test]
fn the_sample_mask_keeps_pixels_by_their_place_in_the_quad() {
    assert_eq!(quad_place(0.5, 0.5), 0);
    assert_eq!(quad_place(1.5, 0.5), 1);
    assert_eq!(quad_place(2.5, 1.5), 2);
    assert_eq!(quad_place(1919.5, 1079.5), 3);
    assert_eq!(quad_pixels(u64::MAX), None);
    // Sample 0 of each pixel is what counts.
    assert_eq!(quad_pixels(0x0001_0001_0001_0001), None);
    assert_eq!(quad_pixels(0), Some(0));
    assert_eq!(quad_pixels(0x0000_0000_0000_ffff), Some(0b0001));
    assert_eq!(quad_pixels(0xffff_ffff_ffff_0000), Some(0b1110));
    assert_eq!(quad_pixels(0x0000_ffff_ffff_0000), Some(0b0110));
    assert_eq!(quad_pixels(0xffff_0000_0000_ffff), Some(0b1001));
    assert_eq!(quad_pixels(0xfffe_fffe_fffe_fffe), Some(0));
    for mask in [0x0000_ffff_ffff_0000u64, 0x0000_0000_0000_ffff, 0x0f0f_f0f0_00ff_ff00] {
        let (a, b) = (quad_pixels(mask).unwrap(), quad_pixels(!mask).unwrap());
        assert_eq!(a ^ b, 0xf, "{mask:#018x}");
    }
    // Every pixel of a 4x4 block is kept by exactly one of two complementary masks.
    let (a, b) = (quad_pixels(0x0000_ffff_ffff_0000).unwrap(), quad_pixels(0xffff_0000_0000_ffff).unwrap());
    for y in 0..4 {
        for x in 0..4 {
            let place = quad_place(x as f32 + 0.5, y as f32 + 0.5);
            assert_ne!(a >> place & 1, b >> place & 1, "({x}, {y})");
        }
    }
}

/// A pixel program translated in the masked form reads one dword the host sets
/// ([`USER_PIXEL_MASK`]), has `SV_Position` in its input signature (given one where
/// [`PixelMask::position_row`] says, after its other rows without a row, when it had none; its
/// own kept when it had one) and loses the early depth test the switch gave it (a discarded
/// pixel must not write depth). The plain translation has none of that, and is the same after a
/// masked one. A row another input has is refused. dxil.dll, where there is one, takes every
/// translation.
#[test]
fn a_masked_pixel_program_reads_the_mask_and_loses_early_depth() {
    let el = |name: &str, kind: u8, row: u32, interp: u8| SigElement { interp, usage: 15, ..element(name, kind, row) };
    // (Depth before the program, early Z then late Z, no kill: a program that may discard
    // and writes no views keeps the late test by default, `VICTORY_EARLY_DEPTH_KILL_LATE`.)
    let early = 0x1410;
    let attribute = el("TEXCOORD", 0, 0, 2);
    let position = el("SV_Position", 3, 1, 4);
    let without = (vec![attribute.clone()], PERSP_CENTER);
    let with = (vec![attribute.clone(), position], PERSP_CENTER | POSITION_XY);
    EARLY_DEPTH_FOR_TESTS.with(|c| c.set(Some(true)));
    // (inputs, the row asked for, the row the position is read from)
    for ((inputs, input_addr), asked, read) in
        [(&without, None, 1), (&without, Some(3), 3), (&with, None, 1), (&with, Some(3), 1)]
    {
        let had = inputs.iter().any(|e| e.kind == 3);
        let what = format!("had SV_Position {had}, row {asked:?}");
        let (given, plain) = translate_ps(inputs, 0, *input_addr, early, None).unwrap();
        assert!(given, "{what}: the plain translation keeps the early test");
        assert!(plain.user_data.iter().all(|u| u.root != RootType::Other(USER_PIXEL_MASK)));
        let plain_inputs = signature(Container::parse(&plain.dxil).unwrap().part(FourCC::ISG1).unwrap().data).unwrap();
        assert_eq!(plain_inputs.iter().any(|e| e.kind == 3), had);
        let (given, masked) = translate_ps(inputs, 0, *input_addr, early, Some(PixelMask { position_row: asked })).unwrap();
        assert!(!given, "{what}: no early depth test in the masked form");
        let words: Vec<_> = masked.user_data.iter().filter(|u| u.root == RootType::Other(USER_PIXEL_MASK)).collect();
        assert_eq!(words.len(), 1, "{what}: one mask dword");
        assert_eq!((words[0].slot, words[0].dword), (0, 0));
        assert!(masked.user_data_dwords() > words[0].index, "the root constants cover the mask");
        let masked_inputs = signature(Container::parse(&masked.dxil).unwrap().part(FourCC::ISG1).unwrap().data).unwrap();
        let positions: Vec<_> = masked_inputs.iter().filter(|e| e.kind == 3).collect();
        assert_eq!(positions.len(), 1, "{what}: one position");
        let attribute_row = masked_inputs.iter().find(|e| e.kind == 0).and_then(|e| e.row);
        assert_eq!(attribute_row, Some(0), "{what}: the attribute keeps its row");
        assert_eq!(positions[0].row, Some(read), "{what}: the position's row");
        assert_ne!(masked.dxil, plain.dxil);
        // The plain translation again: as before the masked one.
        assert_eq!(translate_ps(inputs, 0, *input_addr, early, None).unwrap().1, plain);
    }
    // Where the attribute is, the position is not looked for: that form is refused.
    assert!(translate_ps(&without.0, 0, without.1, early, Some(PixelMask { position_row: Some(0) })).is_err());
    EARLY_DEPTH_FOR_TESTS.with(|c| c.set(None));
}

/// A vertex program that reads POSITION and TEXCOORD and writes them to SV_Position (in row
/// `at`) and TEXCOORD (row 1).
fn vertex(at: u32) -> HostShader {
    use super::bitcode::{Attr, Term};
    use super::shader::Shader;
    let mut s = Shader::new(false);
    s.inputs = vec![element("POSITION", 0, 0), element("TEXCOORD", 0, 1)];
    for e in &mut s.inputs {
        e.usage = 15;
    }
    s.outputs = vec![element("SV_Position", 3, at), element("TEXCOORD", 0, 1)];
    for (i, e) in s.outputs.iter_mut().enumerate() {
        e.usage = 15;
        e.interp = if i == 0 { 4 } else { 2 };
    }
    for id in 0..2 {
        for col in 0..4 {
            let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let v = s.op(s.entry, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), v];
            s.op(s.entry, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        }
    }
    s.m.terminate(s.entry, Term::Ret);
    let vs = HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
    };
    validate(&vs);
    vs
}

/// [`position_row`] finds the row a translated vertex program writes the position in.
#[test]
fn the_position_row_is_where_the_vertex_program_writes_it() {
    for at in [0, 2] {
        assert_eq!(position_row(&vertex(at).dxil), Some(at));
    }
    assert_eq!(position_row(b"not a container"), None);
}

/// A masked pixel program given the `SV_Position` its console signature lacks links to a
/// vertex program that writes the position before its attribute (row 0) or after it (row 2),
/// reading it from the row the vertex program writes it in ([`position_row`]), and draws the
/// attribute in the pixels of each quad the mask keeps; complementary masks cover each pixel
/// once. On the card and on WARP. (In a row after its own instead, as upstream 0938dd9 has
/// it, another fork saw the pipeline refused, E_INVALIDARG, where the vertex program writes the
/// position in row 0.)
#[test]
#[cfg(windows)]
fn a_masked_pixel_program_draws_only_its_pixels_of_each_quad() {
    use super::host::{Draw, Host, Root};
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // The pixel program: TEXCOORD0.x (attr 0, in row 1 of its signature) to mrt0.
    let inputs = [element("TEXCOORD", 0, 1)];
    // One triangle covers an 8x8 target, with attribute values 2, 6, 10.
    let vertices = [
        -1.0, 1.0, 0.5, 1.0, 2.0, 0.0, 0.0, 0.0, -1.0, -3.0, 0.5, 1.0, 6.0, 0.0, 0.0, 0.0, 3.0, 1.0, 0.5, 1.0, 10.0, 0.0,
        0.0, 0.0,
    ];
    let mut ran = 0;
    for (backend, warp) in [("hardware", false), ("WARP", true)] {
        let Ok(host) = Host::new(warp) else { continue };
        for at in [0, 2] {
            let vs = vertex(at);
            let form = PixelMask { position_row: position_row(&vs.dxil) };
            let mut lit_by_mask = Vec::new();
            for (mask, masked) in [(0xf, false), (0b0110, true), (0b1001, true), (0b0001, true), (0b1110, true)] {
                let (_, ps) = translate_ps(&inputs, 1, PERSP_CENTER, 0, masked.then_some(form)).unwrap();
                let mut data = vec![0; ps.user_data_dwords().max(1) as usize];
                if let Some(u) = ps.user_data.iter().find(|u| u.root == RootType::Other(USER_PIXEL_MASK)) {
                    data[u.index as usize] = mask;
                }
                let what = format!("{backend}, position in row {at}, mask {mask:#06b}");
                let (root, pso) = host.pipeline(&vs, &ps).unwrap_or_else(|e| panic!("{what}: the pipeline links: {e}"));
                let out = host
                    .draw(
                        &root,
                        &pso,
                        &Draw {
                            roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(data))],
                            textures: &[],
                            samplers: &[],
                            vertices: &vertices,
                            stride: 32,
                            size: (8, 8),
                            mesh_groups: 0,
                        },
                    )
                    .unwrap_or_else(|e| panic!("{what}: draw: {e}"));
                let lit: Vec<bool> = out.iter().map(|t| t[0] != 0.0).collect();
                for (n, &on) in lit.iter().enumerate() {
                    let (x, y) = (n % 8, n / 8);
                    let kept = mask >> quad_place(x as f32 + 0.5, y as f32 + 0.5) & 1 == 1;
                    // (The attribute runs from 2 to 6 down the target: never 0 where drawn.)
                    assert_eq!(on, kept, "{what}: pixel ({x}, {y}) {:?}", out[n]);
                }
                lit_by_mask.push((mask, lit));
            }
            for pair in [[0b0110, 0b1001], [0b0001, 0b1110]] {
                let [a, b] = pair.map(|m| &lit_by_mask.iter().find(|l| l.0 == m).unwrap().1);
                assert!(a.iter().zip(b).all(|(a, b)| a != b), "{backend}, row {at}: {pair:?}");
            }
        }
        ran += 1;
    }
    if ran == 0 {
        eprintln!("no D3D12 device; skipped");
    }
}
