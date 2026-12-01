//! The run's numbers in a small box at the top left of the picture
//! (`VICTORY_OVERLAY=1`; off by default; every build): the frame rate and
//! a frame's time as the window's caption has them, draws a frame and those
//! dropped without a host pipeline, the card's memory in use of the
//! system's budget, and how many host pipelines are still being made
//! (while there are, frames wait for them and what they draw is missing).
//! White dot letters, each ringed by a dot of opaque black, on a black box
//! at half opacity: the scene shows through the box, and the letters read
//! on bright and dark scenes alike.
//!
//! Ported from another fork (GPL-3.0, as this): its frame-rate line
//! at the top of the picture (`gpu/src/host/menu.rs` `fps_line`,
//! NotRexed, from
//! trustno1-coder/VIctory-NVIDIA 22c6be2; "SHADERS COMPILING: n LEFT"), drawn as its stats panel is
//! (`host/panel.rs`, which this tree has too: `super::panel`), and that
//! panel's pipeline count (TheGeogeo,
//! `host/frametime.rs`). The text is painted on the CPU into a buffer the
//! card can read, once a second when the frame meter has new numbers, as
//! theirs is. What differs from another fork:
//! - Its own switch, off by default (another fork's line is on unless
//!   `FPS_LINE=0`), and the numbers of our frame line (another fork's shows
//!   the rate and the pipelines only).
//! - The box is blended over the picture, not copied onto it: another fork copies
//!   opaque pixels (`CopyTextureRegion`), and a copy cannot blend. What is
//!   painted is the box's dots, a byte each saying what the dot is (the
//!   background, a letter's outline, a letter: [`BACK`], [`EDGE`], [`LIT`]),
//!   into one of [`UPLOADS`] upload buffers in turn, and every present draws
//!   one triangle over the box's corner of the swap chain's buffer, right
//!   after the title's picture was copied there, in the present's own list.
//!   Its pixel shader reads the dot under each pixel straight out of that
//!   buffer (a root shader-resource view: no descriptor heap, no texture,
//!   no copy) and gives the dot's grey and opacity ([`LOOKS`]), which the
//!   pipeline blends over the picture (source alpha, one minus source
//!   alpha; the buffer's alpha left as it is). The pipeline is made per
//!   format of the swap chain, when first needed.
//! - A dot is `height / 540` pixels rounded (another fork: rounded down), so the
//!   baseline's 1,079-line picture gets two, as a 1,080-line one does.
//! - It is left out while the numbers panel (`VICTORY_PANEL`, F3) is shown:
//!   that has the corner, as another fork's line leaves it to the panel.
//!
//! Off, no resource is made and nothing is recorded: the frame meter looks
//! at a switch read once, once a second, and a present finds the
//! presenter's overlay empty, twice. On, the first present with numbers
//! compiles two small shaders and makes a root signature, four upload
//! buffers of some 8 KB (each takes the smallest committed size, 64 KB)
//! and the pipeline of the swap chain's format; then the presenting thread
//! paints some 8,000 dots once a second, and each present records two
//! state changes of the swap chain's buffer (copy destination to render
//! target, then render target to present in place of the copy
//! destination's) and one draw of a box of about 414 x 76 pixels at 1080p,
//! which reads some 8 KB of dots over the bus. Saved frames
//! (`VICTORY_CAPTURE`, `scripts\autotest.ps1 -Captures`) are read from the
//! title's picture before the box is laid on, so they never show it, and
//! A/B frame comparisons stay fair.

use std::sync::OnceLock;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::Ordering;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::font::{CELL, GLYPH, glyph};
use super::{Host, HostList, transition};

/// Whether the overlay is shown (`VICTORY_OVERLAY`: on when set and not `0`).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_OVERLAY"))
}

/// Characters in a line and lines of the box, and its rim in dots.
const COLUMNS: u32 = 34;
const ROWS: u32 = 4;
const RIM: u32 = 2;

/// The texts are painted into one of these in turn, while the card may
/// still read the others (a new text comes at most once a second, at a
/// present, and the swap chain lets at most three presents wait).
const UPLOADS: usize = 4;

/// What the frame meter has for the overlay once a second: per frame over
/// that second, as its line and the window's caption have them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Numbers {
    pub(super) fps: f64,
    /// Milliseconds a frame.
    pub(super) ms: f64,
    pub(super) draws: f64,
    /// Draws and dispatches dropped without a host pipeline.
    pub(super) dropped: f64,
    /// Host pipelines queued and not made yet (`crate::pipeline::making`).
    pub(super) making: u64,
    /// With `VICTORY_AB=keys,...` (diagnostics): whether the switch F5, F6,
    /// F7 flips is on (`crate::ab::keyed`); `None`: no such switch.
    pub(super) keyed: [Option<bool>; 3],
}

/// `v`, made a number the box can show: not below 0, nor NaN.
fn plain(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// A rate or milliseconds in at most five characters: tenths below 100,
/// whole numbers up to 99999 (more shows as 99999).
fn tenths(v: f64) -> String {
    let v = plain(v);
    if v < 99.95 {
        format!("{v:.1}")
    } else {
        format!("{:.0}", v.min(99_999.0))
    }
}

/// A count in at most six characters: whole up to 999999, then millions
/// with a tenth and an M (up to 999.9M).
fn count(v: f64) -> String {
    let v = plain(v);
    if v < 999_999.5 {
        format!("{v:.0}")
    } else {
        format!("{:.1}M", (v / 1e6).min(999.9))
    }
}

/// Bytes as GB (2^30) with a tenth, in at most five characters.
fn gb(bytes: u64) -> String {
    format!("{:.1}", (bytes as f64 / f64::from(1u32 << 30)).min(999.9))
}

/// The box's lines: `n` from the frame meter, `memory` the card's as
/// `Host::video_memory` gives it (budget, in use, then the PC's memory
/// shared with the card: budget, in use).
fn text(n: &Numbers, memory: Option<[u64; 4]>) -> [String; ROWS as usize] {
    [
        format!("FPS {}  FRAME {} MS", tenths(n.fps), tenths(n.ms)),
        format!("DRAWS {}  DROPPED {}", count(n.draws), count(n.dropped)),
        match memory {
            Some([budget, used, _, shared]) => {
                format!("VRAM {}/{} GB  SHARED {}", gb(used), gb(budget), gb(shared))
            }
            None => "VRAM -".to_owned(),
        },
        if n.keyed.iter().any(Option::is_some) {
            let keys: String = n
                .keyed
                .iter()
                .enumerate()
                .filter_map(|(i, on)| on.map(|on| format!(" F{}:{}", 5 + i, u8::from(on))))
                .collect();
            format!("PIPES {}  AB{keys}", count(n.making as f64))
        } else {
            format!("PIPELINES BEING MADE {}", count(n.making as f64))
        },
    ]
}

/// Pixels to a dot for a picture that high: the nearest whole number of
/// 540-line steps, at least one (1080p: two, 2160p: four).
fn scale(height: u32) -> u32 {
    ((height + 270) / 540).max(1)
}

/// The box's size in pixels, a dot being `scale` of them each way: the
/// cells, without the space after the last column and below the last line,
/// and the rim around them.
const fn size(scale: u32) -> (u32, u32) {
    (
        (COLUMNS * CELL.0 - (CELL.0 - GLYPH.0) + 2 * RIM) * scale,
        (ROWS * CELL.1 - (CELL.1 - GLYPH.1) + 2 * RIM) * scale,
    )
}

/// Whether the dot at `x`, `y` (in dots from the box's corner) of the box
/// of `lines` is white.
fn lit(lines: &[String], x: u32, y: u32) -> bool {
    let (Some(x), Some(y)) = (x.checked_sub(RIM), y.checked_sub(RIM)) else {
        return false;
    };
    let (column, row, dx, dy) = (x / CELL.0, y / CELL.1, x % CELL.0, y % CELL.1);
    if dx >= GLYPH.0 || dy >= GLYPH.1 || column >= COLUMNS || row >= ROWS {
        return false;
    }
    let Some(&c) = lines
        .get(row as usize)
        .and_then(|l| l.as_bytes().get(column as usize))
    else {
        return false;
    };
    (glyph(c.to_ascii_uppercase())[dy as usize] >> (GLYPH.0 - 1 - dx)) & 1 != 0
}

/// The box's size in dots (its size at a scale of one): a row of its dots
/// in the upload buffer, and its rows.
const DOTS: (u32, u32) = size(1);

/// Bytes of the box's dots, one each, rounded up to whole 32-bit words
/// (the shader reads words).
const DOT_BYTES: usize = ((DOTS.0 * DOTS.1) as usize).next_multiple_of(4);

/// What a dot of the box is: the background, the outline of a letter (a
/// dot not of a letter next to one, the diagonals too), a letter's.
const BACK: u8 = 0;
const EDGE: u8 = 1;
const LIT: u8 = 2;

/// How each kind of dot ([`BACK`], [`EDGE`], [`LIT`]) is laid over the
/// picture: its grey (0 black, 1 white, in the swap chain's own values, as
/// the overlay's opaque box had them before) and its opacity. The background is black at
/// half, so the scene shows through it; a letter is opaque white, ringed by
/// opaque black, so it reads on a white scene as on a black one.
const LOOKS: [[f32; 2]; 3] = [[0.0, 0.5], [0.0, 1.0], [1.0, 1.0]];

/// The box of `lines` as its dots, row by row ([`DOTS`]), a kind
/// ([`BACK`], [`EDGE`], [`LIT`]) each; [`DOT_BYTES`] long.
fn dots(lines: &[String]) -> Vec<u8> {
    let (width, height) = (DOTS.0 as usize, DOTS.1 as usize);
    let mut lit_here = vec![false; width * height];
    for y in 0..height {
        for x in 0..width {
            lit_here[y * width + x] = lit(lines, x as u32, y as u32);
        }
    }
    let near = |x: usize, y: usize| {
        (y.saturating_sub(1)..=(y + 1).min(height - 1))
            .any(|y| (x.saturating_sub(1)..=(x + 1).min(width - 1)).any(|x| lit_here[y * width + x]))
    };
    let mut out = vec![BACK; DOT_BYTES];
    for y in 0..height {
        for x in 0..width {
            out[y * width + x] = if lit_here[y * width + x] {
                LIT
            } else if near(x, y) {
                EDGE
            } else {
                BACK
            };
        }
    }
    out
}

/// The draw's pixel shader and the root signature in it: the pixel at `p`
/// of the box (whose corner is the picture's) is the kind of its dot,
/// `scale` pixels a dot each way, as [`LOOKS`] has it. The root constants
/// are [`constants`]'.
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants = 10, b0, visibility = SHADER_VISIBILITY_PIXEL), SRV(t0, visibility = SHADER_VISIBILITY_PIXEL)"
cbuffer Box : register(b0) {
    uint scale;
    uint stride;
    uint rows;
    uint unused;
    float2 back_look;
    float2 edge_look;
    float2 lit_look;
};
ByteAddressBuffer dots : register(t0);
[RootSignature(RS)]
float4 paint(float4 p : SV_Position) : SV_Target {
    uint2 d = min(uint2(p.xy) / scale, uint2(stride - 1, rows - 1));
    uint i = d.y * stride + d.x;
    uint kind = (dots.Load(i & ~3u) >> ((i & 3u) * 8u)) & 0xFFu;
    float2 look = kind == 2u ? lit_look : (kind == 1u ? edge_look : back_look);
    return float4(look.xxx, look.y);
}
"#;

/// The root constants of the box drawn `scale` pixels a dot: as `SOURCE`'s
/// `Box` lays them out.
fn constants(scale: u32) -> [u32; 10] {
    let [b, e, l] = LOOKS;
    [
        scale,
        DOTS.0,
        DOTS.1,
        0,
        b[0].to_bits(),
        b[1].to_bits(),
        e[0].to_bits(),
        e[1].to_bits(),
        l[0].to_bits(),
        l[1].to_bits(),
    ]
}

/// The blending of the draw: the dot's grey by its opacity over the
/// picture by what is left; only red, green and blue written (the swap
/// chain's alpha is not shown, and is left as the title's picture had it).
fn blending() -> D3D12_BLEND_DESC {
    let target = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        LogicOpEnable: false.into(),
        SrcBlend: D3D12_BLEND_SRC_ALPHA,
        DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ZERO,
        DestBlendAlpha: D3D12_BLEND_ONE,
        BlendOpAlpha: D3D12_BLEND_OP_ADD,
        LogicOp: D3D12_LOGIC_OP_NOOP,
        RenderTargetWriteMask: (D3D12_COLOR_WRITE_ENABLE_RED.0
            | D3D12_COLOR_WRITE_ENABLE_GREEN.0
            | D3D12_COLOR_WRITE_ENABLE_BLUE.0) as u8,
    };
    D3D12_BLEND_DESC {
        AlphaToCoverageEnable: false.into(),
        IndependentBlendEnable: false.into(),
        RenderTarget: [target; 8],
    }
}

/// What the box is drawn with, made at the first present with numbers and
/// kept for the run: the shaders, the root signature, the upload buffers
/// of its dots and a pipeline per format of the swap chain.
struct Pass {
    vs: Vec<u8>,
    ps: Vec<u8>,
    root: ID3D12RootSignature,
    /// Per swap-chain format, its pipeline (`None`: the host refused it, and
    /// the box is not drawn in that format).
    pipelines: Vec<(DXGI_FORMAT, Option<ID3D12PipelineState>)>,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    /// The upload painted last, the one drawn from.
    turn: usize,
}

// SAFETY: free-threaded objects, and the buffers' memory only written under
// the presenter's lock.
unsafe impl Send for Pass {}

impl Pass {
    fn new(host: &Host) -> windows::core::Result<Pass> {
        use windows::core::s;
        // The corners of a triangle over the whole viewport (the box), as
        // the depth plane's pass has them.
        let vs = super::compile(super::PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let ps = super::compile(SOURCE, s!("paint"), s!("ps_5_1"))?;
        // SAFETY: the root signature is inside the pixel shader's bytes.
        let root: ID3D12RootSignature = unsafe { host.device.CreateRootSignature(0, &ps[..])? };
        let uploads = (0..UPLOADS)
            .map(|_| host.upload_buffer(DOT_BYTES as u64))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(windows::core::Error::empty)?;
        Ok(Pass {
            vs,
            ps,
            root,
            pipelines: Vec::new(),
            uploads,
            turn: 0,
        })
    }

    /// The pipeline that draws the box onto a render target of `format`,
    /// made when first asked for.
    fn pipeline(&mut self, host: &Host, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        if let Some((_, made)) = self.pipelines.iter().find(|(f, _)| *f == format) {
            return made.clone();
        }
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        formats[0] = format;
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer; the description never releases it.
            pRootSignature: unsafe { std::mem::transmute_copy(&self.root) },
            VS: code(&self.vs),
            PS: code(&self.ps),
            BlendState: blending(),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            // No depth: no test, nothing written.
            DepthStencilState: D3D12_DEPTH_STENCIL_DESC::default(),
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: formats,
            DSVFormat: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        // SAFETY: the description points at live data (the shaders' bytes
        // and the root signature, ours).
        let made = match unsafe { host.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) } {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    format = format.0,
                    "the overlay (VICTORY_OVERLAY) cannot be drawn in this format: no pipeline"
                );
                None
            }
        };
        self.pipelines.push((format, made.clone()));
        made
    }

    /// Paints the box of `lines` into the next upload, which is drawn from
    /// then on.
    fn write(&mut self, lines: &[String]) {
        let dots = dots(lines);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of [`DOT_BYTES`], the dots' length,
        // which the card last read three or more presents ago ([`UPLOADS`]).
        unsafe { std::ptr::copy_nonoverlapping(dots.as_ptr(), self.uploads[self.turn].1, dots.len()) };
    }
}

/// The overlay of a presenter; there is none while it is off.
pub(super) struct Overlay {
    lines: Vec<String>,
    /// `lines` are not painted into an upload yet.
    changed: bool,
    pass: Option<Pass>,
    /// The shaders, root signature or buffers could not be made: not drawn.
    failed: bool,
}

impl Overlay {
    /// One if the overlay is on.
    pub(super) fn new() -> Option<Overlay> {
        if !on() {
            return None;
        }
        Some(Overlay {
            lines: Vec::new(),
            changed: false,
            pass: None,
            failed: false,
        })
    }

    /// The frame meter's numbers of the last second, with the card's memory
    /// now.
    pub(super) fn numbers(&mut self, n: &Numbers, memory: Option<[u64; 4]>) {
        self.lines = text(n, memory).into();
        self.changed = true;
    }

    /// Records the draw of the box over `back`, a buffer of the swap chain
    /// of that size and format in the copy-destination state, at its top
    /// left corner. Whether it was drawn: then `back` is left in the
    /// render-target state, else in the copy-destination state. Nothing
    /// before the first numbers.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) -> bool {
        if self.lines.is_empty() || self.failed {
            return false;
        }
        // The numbers panel has the corner while it is shown.
        #[cfg(feature = "diagnostics")]
        if super::panel::shown().load(Ordering::Relaxed) {
            return false;
        }
        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        if self.pass.is_none() {
            match Pass::new(host) {
                Ok(pass) => self.pass = Some(pass),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "the overlay (VICTORY_OVERLAY) cannot be drawn: no shaders, root signature or upload buffers"
                    );
                    self.failed = true;
                    return false;
                }
            }
            self.changed = true;
        }
        let Some(pass) = &mut self.pass else {
            return false;
        };
        if std::mem::take(&mut self.changed) {
            pass.write(&self.lines);
        }
        let Some(pipeline) = pass.pipeline(host, format) else {
            return false;
        };
        let scale = scale(height);
        let (w, h) = size(scale);
        let constants = constants(scale);
        let target = host.rtv(Some(back), None);
        let l = &list.list;
        // SAFETY: an open list (the present's, which records nothing after
        // this but the buffer's way to the present state); live objects (the
        // pass's live as long as the presenter); a render target view made
        // just now; the shader reads only dots of the box, within the upload
        // buffer (it clamps them to the box).
        unsafe {
            l.ResourceBarrier(&[transition(
                back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            l.SetGraphicsRootSignature(&pass.root);
            l.SetPipelineState(&pipeline);
            l.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            l.SetGraphicsRootShaderResourceView(1, pass.uploads[pass.turn].0.GetGPUVirtualAddress());
            l.OMSetRenderTargets(1, Some(&target), false, None);
            l.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            l.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: w.min(width) as i32,
                bottom: h.min(height) as i32,
            }]);
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            l.DrawInstanced(3, 1, 0, 0);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::font::drawable;
    use super::*;

    fn numbers(v: f64, making: u64) -> Numbers {
        Numbers {
            fps: v,
            ms: v,
            draws: v,
            dropped: v,
            making,
            keyed: [None; 3],
        }
    }

    /// Every line fits the box and has only characters with a picture, for
    /// small, usual, huge and broken numbers alike.
    #[test]
    fn lines_fit_and_can_be_drawn() {
        let gb = 1u64 << 30;
        for v in [
            0.0,
            0.04,
            16.66,
            99.94,
            99.96,
            144.0,
            9_999.5,
            123_456.0,
            999_999.4,
            999_999.6,
            7.5e8,
            1e15,
            -3.0,
            f64::NAN,
            f64::INFINITY,
        ] {
            for making in [0, 7, 1_234_567, u64::MAX] {
                for memory in [
                    None,
                    Some([11 * gb, 10 * gb, 16 * gb, gb / 3]),
                    Some([u64::MAX; 4]),
                ] {
                    for keyed in [[None; 3], [Some(true), Some(false), Some(true)], [Some(false), None, None]] {
                        for line in text(&Numbers { keyed, ..numbers(v, making) }, memory) {
                            assert!(
                                line.len() <= COLUMNS as usize,
                                "{line:?} is longer than {COLUMNS}"
                            );
                            assert!(
                                line.bytes().all(drawable),
                                "{line:?} has a character without a picture"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn numbers_are_formatted_as_the_caption_has_them() {
        let n = Numbers {
            fps: 59.94,
            ms: 16.68,
            draws: 3412.4,
            dropped: 0.0,
            making: 123,
            keyed: [None; 3],
        };
        let gb = 1u64 << 30;
        let memory = Some([11 * gb + gb / 2, 5 * gb + gb / 5, 16 * gb, gb / 3]);
        assert_eq!(
            text(&n, memory),
            [
                "FPS 59.9  FRAME 16.7 MS",
                "DRAWS 3412  DROPPED 0",
                "VRAM 5.2/11.5 GB  SHARED 0.3",
                "PIPELINES BEING MADE 123",
            ]
        );
        assert_eq!(text(&n, None)[2], "VRAM -");
        let keyed = Numbers { keyed: [Some(true), Some(false), None], ..n };
        assert_eq!(text(&keyed, None)[3], "PIPES 123  AB F5:1 F6:0");
    }

    #[test]
    fn number_forms() {
        assert_eq!(tenths(99.94), "99.9");
        assert_eq!(tenths(99.96), "100");
        assert_eq!(tenths(144.4), "144");
        assert_eq!(tenths(250_000.0), "99999");
        assert_eq!(tenths(-1.0), "0.0");
        assert_eq!(tenths(f64::NAN), "0.0");
        assert_eq!(count(999_999.4), "999999");
        assert_eq!(count(999_999.6), "1.0M");
        assert_eq!(count(12_345_678.0), "12.3M");
        assert_eq!(count(1e15), "999.9M");
        assert_eq!(gb(0), "0.0");
        assert_eq!(gb(3 << 29), "1.5");
        assert_eq!(gb(u64::MAX), "999.9");
    }

    #[test]
    fn a_dot_is_some_540_lines() {
        assert_eq!(scale(480), 1);
        assert_eq!(scale(540), 1);
        assert_eq!(scale(720), 1);
        assert_eq!(
            scale(1079),
            2,
            "the baseline's picture, drawn one line short"
        );
        assert_eq!(scale(1080), 2);
        assert_eq!(scale(1440), 3);
        assert_eq!(scale(2160), 4);
        assert_eq!(scale(1), 1);
        // Small: at 1080p about a fifth of the picture's width, a tenth of its height.
        assert_eq!(size(2), (414, 76));
        assert!(size(scale(1080)).0 * 4 < 1920 && size(scale(1080)).1 * 10 < 1080);
    }

    #[test]
    fn a_box_is_painted() {
        let lines = vec!["I".to_owned(), " i".to_owned()];
        let painted = dots(&lines);
        assert_eq!(painted.len(), DOT_BYTES);
        assert_eq!(DOT_BYTES % 4, 0, "the shader reads whole words");
        assert!(DOT_BYTES >= (DOTS.0 * DOTS.1) as usize);
        let at = |x: u32, y: u32| painted[(y * DOTS.0 + x) as usize];
        // The rim is background; the I's top row (.###.) is lit in its
        // middle, its first dot is the outline, and so is the dot above it
        // and the one before the rim's last.
        assert_eq!(at(0, 0), BACK);
        assert_eq!(at(RIM + 2, RIM), LIT);
        assert_eq!(at(RIM + 1, RIM), LIT);
        assert_eq!(at(RIM, RIM), EDGE);
        assert_eq!(at(RIM + 2, RIM - 1), EDGE);
        assert_eq!(at(RIM - 1, RIM - 1), BACK, "no dot of the I is next to it");
        assert_eq!(at(RIM - 2, RIM), BACK);
        // Small letters are shown as capitals, a line and a cell on.
        assert_eq!(at(RIM + CELL.0 + 2, RIM + CELL.1), LIT);
        // Nothing past a line's end, nor in the last dot of the box.
        assert_eq!(at(RIM + CELL.0 * 2 + 2, RIM + CELL.1), BACK);
        assert_eq!(at(DOTS.0 - 1, DOTS.1 - 1), BACK);
        // The words' padding past the last dot is background too.
        assert!(painted[(DOTS.0 * DOTS.1) as usize..].iter().all(|d| *d == BACK));
    }

    /// The background lets half the scene through; a letter and its outline
    /// none: a letter is white and its outline black over any scene.
    #[test]
    fn the_background_is_half_seen_through_and_the_letters_not() {
        assert_eq!(LOOKS[BACK as usize], [0.0, 0.5], "black at half");
        assert_eq!(LOOKS[EDGE as usize], [0.0, 1.0], "opaque black");
        assert_eq!(LOOKS[LIT as usize], [1.0, 1.0], "opaque white");
        // The pipeline's blending: the dot's grey by its alpha, the scene by
        // one minus it (`blending`).
        let b = blending().RenderTarget[0];
        assert!(b.BlendEnable.as_bool());
        assert_eq!((b.SrcBlend, b.DestBlend, b.BlendOp), (D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD));
        assert_eq!(b.RenderTargetWriteMask, 7, "red, green and blue; not alpha");
        let over = |kind: u8, scene: f32| {
            let [grey, alpha] = LOOKS[kind as usize];
            grey * alpha + scene * (1.0 - alpha)
        };
        for scene in [0.0, 0.25, 0.5, 1.0] {
            assert_eq!(over(LIT, scene), 1.0);
            assert_eq!(over(EDGE, scene), 0.0);
            assert_eq!(over(BACK, scene), scene / 2.0);
        }
    }

    /// Every dot of a letter is opaque, and so is every dot next to one
    /// (its outline); every other dot is the half-seen background.
    #[test]
    fn letters_and_their_outlines_are_opaque() {
        let lines: Vec<String> = vec![
            "FPS 59.9  FRAME 16.7 MS".into(),
            "8".repeat(COLUMNS as usize),
            String::new(),
            "W.M/-* PIPELINES BEING MADE 123".into(),
        ];
        let painted = dots(&lines);
        let (width, height) = DOTS;
        let alpha = |x: u32, y: u32| LOOKS[painted[(y * width + x) as usize] as usize][1];
        for y in 0..height {
            for x in 0..width {
                let near = (y.saturating_sub(1)..=(y + 1).min(height - 1))
                    .any(|y| (x.saturating_sub(1)..=(x + 1).min(width - 1)).any(|x| lit(&lines, x, y)));
                let want = if near { 1.0 } else { 0.5 };
                assert_eq!(alpha(x, y), want, "the dot at {x}, {y}");
                assert_eq!(painted[(y * width + x) as usize] == LIT, lit(&lines, x, y));
            }
        }
        // The outline fits inside the rim: the box's outer ring of dots is
        // background whatever the text.
        for x in 0..width {
            assert_eq!(alpha(x, 0), 0.5);
            assert_eq!(alpha(x, height - 1), 0.5);
        }
        for y in 0..height {
            assert_eq!(alpha(0, y), 0.5);
            assert_eq!(alpha(width - 1, y), 0.5);
        }
    }

    /// The root constants are as the shader's `Box` has them: the scale,
    /// the box's dots, then each kind's grey and alpha.
    #[test]
    fn the_constants_are_laid_out_as_the_shader_reads_them() {
        let c = constants(2);
        assert_eq!(&c[..4], &[2, DOTS.0, DOTS.1, 0]);
        let looks: Vec<f32> = c[4..].iter().map(|v| f32::from_bits(*v)).collect();
        assert_eq!(looks, LOOKS.concat());
        assert_eq!(DOTS, (207, 38));
        assert!(SOURCE.contains("num32BitConstants = 10"));
    }

    /// The draw's shaders compile, and the pixel shader carries the root
    /// signature (no device needed).
    #[test]
    fn the_shaders_compile() {
        use windows::core::s;
        assert!(super::super::compile(super::super::PLANE_CORNERS, s!("corner"), s!("vs_5_1")).is_ok());
        let ps = super::super::compile(SOURCE, s!("paint"), s!("ps_5_1"));
        assert!(ps.is_ok(), "{ps:?}");
        // The root signature's part of the compiled container.
        assert!(ps.unwrap().windows(4).any(|w| w == b"RTS0"));
    }

    /// A white dot of `lines` lies inside the box, so none is cut off: the
    /// last column's and the last line's dots are within it.
    #[test]
    fn the_last_cell_is_inside_the_box() {
        let full: Vec<String> = (0..ROWS).map(|_| "8".repeat(COLUMNS as usize)).collect();
        let (width, height) = size(1);
        let last = (RIM + (COLUMNS - 1) * CELL.0, RIM + (ROWS - 1) * CELL.1);
        // The 8's top row is lit in its middle three dots, its bottom row too.
        assert!(lit(&full, last.0 + 1, last.1));
        assert!(lit(&full, last.0 + 3, last.1 + GLYPH.1 - 1));
        assert_eq!(
            (last.0 + GLYPH.0 + RIM, last.1 + GLYPH.1 + RIM),
            (width, height)
        );
        // Past the last column and the last line nothing is lit.
        assert!(!lit(&full, width, RIM));
        assert!(!lit(&full, RIM, height));
    }
}
