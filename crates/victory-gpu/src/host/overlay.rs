//! The run's numbers at the top left of the picture (`VICTORY_OVERLAY=1`;
//! off by default; every build), a line each in two columns, a dim label
//! and its value:
//!
//! ```text
//! VINA      diagnostics build  0:07:03          (light blue)
//! card      NVIDIA GeForce RTX 5070
//! output    1920x1080  window 1920x1080
//! render    1918x1079  (0.999)
//! upscaler  the title's own temporal one
//! fps       19.4   1 % low 11.9                  (red below 30, else green)
//! frame     51.5 ms   longest 89 ms
//! draws     5111   pipelines due 0               (amber while some are due)
//! dropped   0                                    (red while some are)
//! CPU       game 69 % (11.0/16)  system 77 %
//! submit    preparing 30.1 ms  card wait 4.4 ms
//! GPU load  game 87 %  all 90 %  (3d)
//! VRAM      5.2 / 11.5 GB                        (red over the budget)
//! RAM       26.4 / 61.6 GB
//! PIPES     12  AB F5:1 F6:0                     (with VICTORY_AB=keys,...)
//! ```
//!
//! Lines that do not apply are left out (no render scale asked: the title's
//! own; no upscaler asked for or implied: no line). The frame rate, a
//! frame's time, draws, dropped draws (draws and dispatches a frame dropped
//! without a host pipeline), the pipelines being made and the
//! submission times are the frame meter's of the last second (its line and
//! the window's caption have the same); the 1 % low (the mean of the
//! slowest 1 % of the last 10 s of frames, as a rate) and the longest frame
//! (of the last second) come from the presents' own times. Everything else
//! is read by a thread of the overlay's own ("victory-overlay", at the
//! lowest priority), once each time the meter has new numbers (once a
//! second): the process's and the system's processor time
//! (`GetProcessTimes`, `GetSystemTimes`), the card's memory in use of the
//! budget (`Host::video_memory`, as the memory line has it), the process's
//! memory over the PC's (the private working set, the "Memory" column of
//! Task Manager, where Windows gives it, else the working set; over the
//! physical memory), the window's size, and the card's 3D load from
//! Windows' performance counters (`counters.rs`;
//! `VICTORY_OVERLAY_COUNTERS=0` leaves it out). That thread also lays out
//! the text and makes the letters (`glyphs.rs`: Consolas in bold, drawn by
//! GDI with grey anti-aliasing into an atlas, 19 pixels at 1080p, again only
//! when the picture's height changes); the presenting thread only takes the
//! newest text when it can without waiting, and copies it into an upload
//! buffer (1.6 KB once a second, and the atlas, some 21 KB at 1080p, into
//! each of the [`UPLOADS`] buffers once after it was made). So no system
//! call is made on the presenting thread for the overlay but the time of
//! each present (`Instant::now`, which the frame meter takes too).
//!
//! There is no box and no outline: only the letters are laid over the
//! scene, each pixel its ink ([`LOOKS`]: light grey values, lighter grey
//! labels, a light blue first line, red, green and amber values to look at)
//! by how much of it the letter covers, over a soft dark shadow a pixel
//! down and right (at 1080p), so the scene shows everywhere else. The
//! letters are bold, and their inks light and saturated, to stand on a dark
//! or busy scene; the shadow keeps them readable on a bright one (sky,
//! snow) and hardly shows on a dark one (`VICTORY_OVERLAY_SHADOW=0`: none).
//!
//! Ported from another fork (GPL-3.0, as this): its frame-rate line
//! at the top of the picture (`gpu/src/host/menu.rs` `fps_line`,
//! NotRexed, from
//! trustno1-coder/VIctory-NVIDIA 22c6be2; "SHADERS COMPILING: n LEFT"), drawn as its stats panel is
//! (`host/panel.rs`, which this tree has too: `super::panel`), and that
//! panel's pipeline count (TheGeogeo,
//! `host/frametime.rs`). The text is made on the CPU into a buffer the
//! card can read, once a second when the frame meter has new numbers, as
//! theirs is. What differs from another fork:
//! - Its own switch, off by default (another fork's line is on unless
//!   `FPS_LINE=0`), and the numbers of our frame line and more (another
//!   fork's shows the rate and the pipelines only).
//! - The letters are blended over the picture, not copied onto it: another
//!   fork copies opaque pixels (`CopyTextureRegion`), and a copy cannot
//!   blend. What is written is the text, a character and its ink for each
//!   cell of [`ROWS`] lines of [`COLUMNS`], and the atlas of the letters'
//!   pictures after it, into one of [`UPLOADS`] upload buffers in turn, and
//!   every present draws one triangle over the text's corner of the swap
//!   chain's buffer, right after the title's picture was copied there, in
//!   the present's own list. Its pixel shader reads the cell under each
//!   pixel, then that pixel of its character's picture, straight out of
//!   that buffer (a root shader-resource view: no descriptor heap, no
//!   texture, no copy, no filtering: a pixel of the atlas is a pixel of the
//!   picture) and gives the ink's colour at the letter's cover as its
//!   opacity, which the pipeline blends over the picture (source alpha, one
//!   minus source alpha; the buffer's alpha left as it is). The pipeline is
//!   made per format of the swap chain, when first needed. The colours are
//!   in the swap chain's own values.
//! - The letters follow the picture's height (`glyphs::em`; another fork:
//!   dots of `height / 540` pixels rounded down), so the baseline's
//!   1,079-line picture gets the size a 1,080-line one does.
//! - It is left out while the numbers panel (`VICTORY_PANEL`, F3) is shown:
//!   that has the corner, as another fork's line leaves it to the panel.
//!
//! Off, no resource and no thread is made and nothing is recorded: the
//! frame meter looks at a switch read once, once a second, and a present
//! finds the presenter's overlay empty, twice. On, the overlay's thread is
//! made with the presenter; the first present with a text compiles two
//! small shaders and makes a root signature, four upload buffers of some
//! 194 KB (the text and the largest atlas; each takes 256 KB committed) and
//! the pipeline of the swap chain's format; then each present records two
//! state changes of the swap chain's buffer (copy destination to render
//! target, then render target to present in place of the copy
//! destination's) and one draw over the text, about 470 x 330 pixels at
//! 1080p, which reads its cells and letters over the bus. Saved frames
//! (`VICTORY_CAPTURE`, `scripts\autotest.ps1 -Captures`) are read from the
//! title's picture before the text is laid on, so they never show it, and
//! A/B frame comparisons stay fair.

mod counters;
mod glyphs;
mod sample;

use std::sync::{Arc, Mutex, OnceLock};
#[cfg(feature = "diagnostics")]
use std::sync::atomic::Ordering;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use self::glyphs::{ATLAS_BYTES, Atlas};
use super::{Host, HostList, transition};

/// Whether the overlay is shown (`VICTORY_OVERLAY`: on when set and not `0`).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_OVERLAY"))
}

/// Characters in a line, those of its label column (the label and the
/// space after it), and lines at most.
const COLUMNS: u32 = 52;
const LABEL: usize = 10;
const ROWS: u32 = 16;

/// The texts are written into one of these in turn, while the card may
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
    /// Milliseconds a frame preparing the title's submissions on the CPU,
    /// then waiting for the card (the frame line's "preparing" and "on the
    /// GPU").
    pub(super) submit: [f64; 2],
}

/// The ink of a character: white (values), dim (labels), light blue (the
/// first line), red, green and amber (a value to look at).
const WHITE: u8 = 0;
const DIM: u8 = 1;
const BLUE: u8 = 2;
const RED: u8 = 3;
const GREEN: u8 = 4;
const AMBER: u8 = 5;
const INKS: usize = 6;

/// Each ink's red, green, blue (in the swap chain's own values) and
/// opacity where a letter covers a pixel whole; a pixel it covers in part
/// takes that part of the opacity, one it does not cover none. Without a
/// box behind them the labels are a lighter grey than they were on it, and
/// still dimmer than the values.
const LOOKS: [[f32; 4]; INKS] = [
    [0.95, 0.95, 0.95, 1.0],
    [0.74, 0.77, 0.82, 1.0],
    [0.55, 0.78, 1.0, 1.0],
    [1.0, 0.36, 0.33, 1.0],
    [0.45, 0.9, 0.45, 1.0],
    [1.0, 0.76, 0.3, 1.0],
];

/// A line of the text: a label in the left column and a value after it,
/// each in its ink.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    label: String,
    value: String,
    label_ink: u8,
    value_ink: u8,
}

impl Row {
    /// A dim label and a white value.
    fn new(label: &str, value: String) -> Row {
        Row {
            label: label.to_owned(),
            value,
            label_ink: DIM,
            value_ink: WHITE,
        }
    }

    /// The same, its value in `ink`.
    fn ink(self, ink: u8) -> Row {
        Row { value_ink: ink, ..self }
    }
}

/// What the sampling thread has read for the text, beside the frame
/// meter's numbers (`sample.rs`).
#[derive(Clone, Debug, Default, PartialEq)]
struct Sampled {
    /// Seconds since the process started.
    up: u64,
    /// The card's name.
    card: String,
    /// The window's inside, in pixels.
    window: Option<(u32, u32)>,
    /// `VICTORY_RENDER_SCALE` as asked (0.2 to 1), and whether
    /// `VICTORY_OWN_UPSCALER` is on.
    scale: Option<f64>,
    own_upscaler: bool,
    /// Since the last look: the process's processor time as cores' worth,
    /// the logical processors, and the share of the whole system's that
    /// was busy (0 to 1).
    cpu: Option<(f64, u32, f64)>,
    /// The card's 3D engine busy, for this process and for all (0 to 1).
    gpu: Option<(f64, f64)>,
    /// The card's memory as `Host::video_memory` has it (budget and use of
    /// the card's, budget and use of the PC's shared with it).
    video: Option<[u64; 4]>,
    /// The process's memory in use (its private working set, else its
    /// working set) and the PC's physical memory.
    ram: Option<[u64; 2]>,
}

/// The build, as the first line names it.
const BUILD: &str = if cfg!(feature = "diagnostics") {
    "diagnostics build"
} else if cfg!(debug_assertions) {
    "debug build"
} else {
    "release build"
};

/// `v`, made a number the text can show: not below 0, nor NaN.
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

/// A share (1 is all) as whole per cents, at most three characters.
fn percent(v: f64) -> String {
    format!("{:.0}", (plain(v) * 100.0).min(999.0))
}

/// Bytes as GB (2^30) with a tenth, in at most five characters.
fn gb(bytes: u64) -> String {
    format!("{:.1}", (bytes as f64 / f64::from(1u32 << 30)).min(999.9))
}

/// The text's lines: `n` from the frame meter, `output` the swap chain's
/// size, `low` the 1 % low as a rate and `longest` the longest frame of the
/// last second in ms, `s` what the sampling thread read.
fn rows(n: &Numbers, output: (u32, u32), (low, longest): (f64, f64), s: &Sampled) -> Vec<Row> {
    let mut rows = Vec::with_capacity(ROWS as usize);
    let up = s.up;
    rows.push(Row {
        label: "VINA".to_owned(),
        value: format!("{BUILD}  {}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60),
        label_ink: BLUE,
        value_ink: BLUE,
    });
    if !s.card.is_empty() {
        rows.push(Row::new("card", s.card.clone()));
    }
    let (width, height) = output;
    rows.push(Row::new(
        "output",
        match s.window {
            Some((w, h)) => format!("{width}x{height}  window {w}x{h}"),
            None => format!("{width}x{height}"),
        },
    ));
    rows.push(Row::new(
        "render",
        match s.scale {
            Some(scale) => format!(
                "{:.0}x{:.0}  ({scale:.3})",
                f64::from(width) * scale,
                f64::from(height) * scale
            ),
            None => "the title's own scale".to_owned(),
        },
    ));
    if s.own_upscaler {
        rows.push(Row::new("upscaler", "the title's own temporal one".to_owned()));
    } else if s.scale.is_some_and(|scale| scale < 1.0) {
        rows.push(Row::new("upscaler", "the title's pick (FSR on Series S)".to_owned()));
    }
    rows.push(
        Row::new("fps", format!("{}   1 % low {}", tenths(n.fps), tenths(low)))
            .ink(if plain(n.fps) < 30.0 { RED } else { GREEN }),
    );
    rows.push(Row::new(
        "frame",
        format!("{} ms   longest {} ms", tenths(n.ms), count(longest)),
    ));
    rows.push(
        Row::new(
            "draws",
            format!("{}   pipelines due {}", count(n.draws), count(n.making as f64)),
        )
        .ink(if n.making > 0 { AMBER } else { WHITE }),
    );
    let dropped = count(n.dropped);
    rows.push(Row::new("dropped", dropped.clone()).ink(if dropped == "0" { WHITE } else { RED }));
    if let Some((cores, logical, system)) = s.cpu {
        rows.push(Row::new(
            "CPU",
            format!(
                "game {} % ({}/{logical})  system {} %",
                percent(cores / f64::from(logical.max(1))),
                tenths(cores),
                percent(system)
            ),
        ));
    }
    rows.push(Row::new(
        "submit",
        format!(
            "preparing {} ms  card wait {} ms",
            tenths(n.submit[0]),
            tenths(n.submit[1])
        ),
    ));
    if let Some((ours, all)) = s.gpu {
        rows.push(Row::new(
            "GPU load",
            format!("game {} %  all {} %  (3d)", percent(ours), percent(all)),
        ));
    }
    match s.video {
        Some([budget, used, _, _]) => rows.push(
            Row::new("VRAM", format!("{} / {} GB", gb(used), gb(budget))).ink(if used > budget { RED } else { WHITE }),
        ),
        None => rows.push(Row::new("VRAM", "-".to_owned())),
    }
    if let Some([used, total]) = s.ram {
        rows.push(Row::new("RAM", format!("{} / {} GB", gb(used), gb(total))));
    }
    if n.keyed.iter().any(Option::is_some) {
        let keys: String = n
            .keyed
            .iter()
            .enumerate()
            .filter_map(|(i, on)| on.map(|on| format!(" F{}:{}", 5 + i, u8::from(on))))
            .collect();
        rows.push(Row::new("PIPES", format!("{}  AB{keys}", count(n.making as f64))));
    }
    rows.truncate(ROWS as usize);
    rows
}

/// The characters of `row` and their inks, at most [`COLUMNS`]: the label,
/// padded to the label column, then the value. A character the atlas has
/// no picture for (not printable ASCII, as a letter of a name may be) is a
/// question mark.
fn cells(row: &Row) -> Vec<(u8, u8)> {
    let shown = |c: char| if c == ' ' || c.is_ascii_graphic() { c as u8 } else { b'?' };
    let mut out: Vec<(u8, u8)> = row
        .label
        .chars()
        .take(LABEL - 1)
        .map(|c| (shown(c), row.label_ink))
        .collect();
    out.resize(LABEL, (b' ', row.label_ink));
    out.extend(row.value.chars().map(|c| (shown(c), row.value_ink)));
    out.truncate(COLUMNS as usize);
    out
}

/// Bytes of the text in an upload buffer: a character and its ink for
/// each cell of [`ROWS`] lines of [`COLUMNS`], line by line. The atlas
/// follows it.
const TEXT_BYTES: usize = (COLUMNS * ROWS * 2) as usize;

/// Bytes of an upload buffer: the text and the largest atlas.
const UPLOAD_BYTES: usize = TEXT_BYTES + ATLAS_BYTES;

// The shader reads whole words, and the atlas starts on one; the root
// constants and the view fit the root signature's 64 words.
const _: () = assert!(TEXT_BYTES.is_multiple_of(4) && CONSTANTS + 2 <= 64);

/// The text of `rows` as the shader reads it ([`TEXT_BYTES`]; cells past a
/// line's end are spaces, lines past [`ROWS`] left out), and the widest
/// line's characters.
fn text(rows: &[Row]) -> (Vec<u8>, u32) {
    let mut out = [b' ', WHITE].repeat(TEXT_BYTES / 2);
    let mut widest = 0usize;
    for (y, row) in rows.iter().take(ROWS as usize).enumerate() {
        let line = cells(row);
        widest = widest.max(line.len());
        for (x, (c, ink)) in line.into_iter().enumerate() {
            let at = (y * COLUMNS as usize + x) * 2;
            out[at..at + 2].copy_from_slice(&[c, ink]);
        }
    }
    (out, widest as u32)
}

/// What a text covers: the widest line's characters, its lines, and a
/// character's cell in pixels (wide, high; the atlas's).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    columns: u32,
    rows: u32,
    cell: (u32, u32),
}

/// A text made by the overlay's thread: its cells ([`text`]), what it
/// covers, and the atlas of its letters (the same one, shared, until the
/// letters' size changes).
struct Painted {
    text: Vec<u8>,
    layout: Layout,
    atlas: Arc<Atlas>,
}

impl Painted {
    fn new(rows: &[Row], atlas: &Arc<Atlas>) -> Painted {
        let (text, columns) = text(rows);
        Painted {
            text,
            layout: Layout {
                columns,
                rows: (rows.len() as u32).min(ROWS),
                cell: atlas.cell,
            },
            atlas: atlas.clone(),
        }
    }
}

/// Pixels between the picture's corner and the text, each way, for a
/// picture that high: a 120th of it (1080p: 9), at least 2.
fn margin(height: u32) -> u32 {
    ((height + 60) / 120).max(2)
}

/// The draw's pixel shader and the root signature in it: the pixel at `p`
/// of the text (whose corner is `origin` of the picture) is in the cell of
/// a character and its ink; the shader gives the ink's colour ([`LOOKS`])
/// at the opacity of that pixel of the character's picture in the atlas.
/// Under the letters, `shadow` pixels down and right, lies their soft
/// shadow: the letters' cover over the 3 x 3 pixels around there, averaged,
/// doubled less a fifth and at most whole, black at [`SHADOW_ALPHA`]. It is
/// what keeps the light letters readable over a bright sky or snow without
/// a box or an outline; over a dark picture it hardly shows. `shadow` 0: no
/// shadow. The root constants are [`constants`]'.
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants = 36, b0, visibility = SHADER_VISIBILITY_PIXEL), SRV(t0, visibility = SHADER_VISIBILITY_PIXEL)"
cbuffer Text : register(b0) {
    uint2 origin;
    uint2 cell;
    uint columns;
    uint rows;
    uint atlas;
    uint inks;
    float4 looks[6];
    uint shadow;
    float shadow_alpha;
    uint2 unused;
};
ByteAddressBuffer text : register(t0);
uint byte_at(uint i) {
    return (text.Load(i & ~3u) >> ((i & 3u) * 8u)) & 0xFFu;
}
// The cover of the text's pixel `at` and its cell's ink (none outside the text).
float cover_at(int2 at, out uint ink) {
    ink = 0u;
    float cover = 0.0;
    if (all(at >= 0) && at.x < int(columns * cell.x) && at.y < int(rows * cell.y)) {
        uint2 c = uint2(at) / cell;
        uint2 d = uint2(at) - c * cell;
        uint i = (c.y * columns + c.x) * 2u;
        uint picture = clamp(byte_at(i), 32u, 126u) - 32u;
        ink = min(byte_at(i + 1u), inks - 1u);
        cover = byte_at(atlas + (picture * cell.y + d.y) * cell.x + d.x) / 255.0;
    }
    return cover;
}
[RootSignature(RS)]
float4 paint(float4 p : SV_Position) : SV_Target {
    int2 at = int2(p.xy) - int2(origin);
    uint ink;
    float cover = cover_at(at, ink);
    float4 look = looks[ink];
    float a = look.a * cover;
    float under = 0.0;
    if (shadow != 0u) {
        uint other;
        int2 s = at - int(shadow);
        [unroll] for (int y = -1; y <= 1; y++) {
            [unroll] for (int x = -1; x <= 1; x++) {
                under += cover_at(s + int2(x, y), other);
            }
        }
        under = min(under / 9.0 * 1.6, 1.0) * shadow_alpha;
    }
    // The letter over its shadow, the two over the picture by the blending.
    float alpha = a + under * (1.0 - a);
    float3 rgb = alpha > 0.0 ? look.rgb * (a / alpha) : float3(0.0, 0.0, 0.0);
    return float4(rgb, alpha);
}
"#;

/// The shadow's opacity where it is whole.
const SHADOW_ALPHA: f32 = 0.8;

/// Pixels the shadow lies down and right of the letters for letters `cell`
/// high: one at 1080p (a 22nd of the cell, at least one), none with
/// `VICTORY_OVERLAY_SHADOW=0`.
fn shadow(cell: (u32, u32)) -> u32 {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_OVERLAY_SHADOW").is_none_or(|v| v != "0"));
    if on { ((cell.1 + 11) / 22).max(1) } else { 0 }
}

/// The root constants of the text at `origin` of the picture in cells of
/// `cell` pixels: as `SOURCE`'s `Text` lays them out (the corner, the cell,
/// the text's columns and lines, where the atlas starts, the inks, each
/// ink's look, then the shadow's offset and opacity and two unused words).
fn constants(origin: (u32, u32), cell: (u32, u32), shadow: u32) -> [u32; CONSTANTS] {
    let mut c = [0; CONSTANTS];
    c[..8].copy_from_slice(&[
        origin.0,
        origin.1,
        cell.0,
        cell.1,
        COLUMNS,
        ROWS,
        TEXT_BYTES as u32,
        INKS as u32,
    ]);
    for (to, v) in c[8..].iter_mut().zip(LOOKS.iter().flatten()) {
        *to = v.to_bits();
    }
    c[8 + 4 * INKS] = shadow;
    c[8 + 4 * INKS + 1] = SHADOW_ALPHA.to_bits();
    c
}

/// Words of the root constants: [`constants`]'.
const CONSTANTS: usize = 8 + 4 * INKS + 4;

/// The blending of the draw: the ink's colour by its opacity (how much of
/// the pixel the letter covers) over the picture by what is left; only
/// red, green and blue written (the swap chain's alpha is not shown, and is
/// left as the title's picture had it).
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

/// An upload buffer of the text: the buffer, its mapped memory, and the
/// atlas it holds after the text (`None`: none yet).
struct Upload {
    buffer: ID3D12Resource,
    at: *mut u8,
    atlas: Option<Arc<Atlas>>,
}

/// What the text is drawn with, made at the first present with a text and
/// kept for the run: the shaders, the root signature, the upload buffers
/// of the text and its letters and a pipeline per format of the swap chain.
struct Pass {
    vs: Vec<u8>,
    ps: Vec<u8>,
    root: ID3D12RootSignature,
    /// Per swap-chain format, its pipeline (`None`: the host refused it, and
    /// the text is not drawn in that format).
    pipelines: Vec<(DXGI_FORMAT, Option<ID3D12PipelineState>)>,
    uploads: Vec<Upload>,
    /// The upload written last, the one drawn from.
    turn: usize,
}

// SAFETY: free-threaded objects, and the buffers' memory only written under
// the presenter's lock.
unsafe impl Send for Pass {}

impl Pass {
    fn new(host: &Host) -> windows::core::Result<Pass> {
        use windows::core::s;
        // The corners of a triangle over the whole viewport (the text), as
        // the depth plane's pass has them.
        let vs = super::compile(super::PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let ps = super::compile(SOURCE, s!("paint"), s!("ps_5_1"))?;
        // SAFETY: the root signature is inside the pixel shader's bytes.
        let root: ID3D12RootSignature = unsafe { host.device.CreateRootSignature(0, &ps[..])? };
        let uploads = (0..UPLOADS)
            .map(|_| {
                host.upload_buffer(UPLOAD_BYTES as u64)
                    .map(|(buffer, at)| Upload { buffer, at, atlas: None })
            })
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

    /// The pipeline that draws the text onto a render target of `format`,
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

    /// Copies a text into the next upload, which is drawn from then on;
    /// its atlas too unless that upload holds it already (so an atlas is
    /// copied once into each upload after it was made).
    fn write(&mut self, painted: &Painted) {
        self.turn = (self.turn + 1) % UPLOADS;
        let upload = &mut self.uploads[self.turn];
        let text = painted.text.len().min(TEXT_BYTES);
        // SAFETY: a mapped upload buffer of [`UPLOAD_BYTES`], the text at its
        // start, the atlas after [`TEXT_BYTES`], at most [`ATLAS_BYTES`];
        // the card last read it three or more presents ago ([`UPLOADS`]).
        unsafe { std::ptr::copy_nonoverlapping(painted.text.as_ptr(), upload.at, text) };
        if !upload.atlas.as_ref().is_some_and(|held| Arc::ptr_eq(held, &painted.atlas)) {
            let cover = painted.atlas.cover.len().min(ATLAS_BYTES);
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(painted.atlas.cover.as_ptr(), upload.at.add(TEXT_BYTES), cover) };
            upload.atlas = Some(painted.atlas.clone());
        }
    }
}

/// What a present hands the overlay's thread once a second: the frame
/// meter's numbers, the presents' times since the last hand (ms), the swap
/// chain's size and the window.
struct Hand {
    numbers: Numbers,
    times: Vec<f32>,
    output: (u32, u32),
    window: isize,
}

/// The overlay of a presenter; there is none while it is off.
pub(super) struct Overlay {
    pass: Option<Pass>,
    /// The shaders, root signature or buffers could not be made: not drawn.
    failed: bool,
    /// What the text in the upload drawn from covers (`None`: none written
    /// yet).
    layout: Option<Layout>,
    /// The swap chain's size at the last draw.
    output: (u32, u32),
    /// The last present, and the times between presents since the last
    /// hand (ms).
    last: Option<Instant>,
    times: Vec<f32>,
    /// To the overlay's thread (`None`: it could not be made), and the text
    /// it made last, until a present takes it.
    to: Option<std::sync::mpsc::Sender<Hand>>,
    painted: Arc<Mutex<Option<Painted>>>,
}

impl Overlay {
    /// One if the overlay is on, with its thread.
    pub(super) fn new() -> Option<Overlay> {
        if !on() {
            return None;
        }
        let painted = Arc::new(Mutex::new(None));
        Some(Overlay {
            pass: None,
            failed: false,
            layout: None,
            output: (0, 0),
            last: None,
            times: Vec::new(),
            to: sample::start(painted.clone()),
            painted,
        })
    }

    /// Counts a present, `window` the presenter's; with `numbers`, the
    /// frame meter's of the last second, hands those and the presents'
    /// times on to the overlay's thread, which makes the text anew.
    pub(super) fn presented(&mut self, numbers: Option<Numbers>, window: HWND) {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now)
            && self.times.len() < 4096
        {
            self.times.push((now - last).as_secs_f32() * 1000.0);
        }
        let Some(numbers) = numbers else { return };
        let hand = Hand {
            numbers,
            times: std::mem::take(&mut self.times),
            output: self.output,
            window: window.0 as isize,
        };
        // (Gone if its thread ended: then the text stays as it was.)
        if !self.to.as_ref().is_some_and(|to| to.send(hand).is_ok()) {
            self.to = None;
        }
    }

    /// Records the draw of the text over `back`, a buffer of the swap chain
    /// of that size and format in the copy-destination state, near its top
    /// left corner ([`margin`]). Whether it was drawn: then `back` is left
    /// in the render-target state, else in the copy-destination state.
    /// Nothing before the first text.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) -> bool {
        self.output = (width, height);
        if self.failed {
            return false;
        }
        // The numbers panel has the corner while it is shown.
        #[cfg(feature = "diagnostics")]
        if super::panel::shown().load(Ordering::Relaxed) {
            return false;
        }
        // The newest text, if the overlay's thread is not making one just
        // now (the present never waits for it).
        let fresh = self.painted.try_lock().ok().and_then(|mut slot| slot.take());
        if fresh.is_none() && self.layout.is_none() {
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
        }
        let Some(pass) = &mut self.pass else {
            return false;
        };
        if let Some(painted) = fresh {
            pass.write(&painted);
            self.layout = Some(painted.layout);
        }
        let Some(layout) = self.layout else {
            return false;
        };
        let margin = margin(height);
        // The text, and its shadow's reach down and right of it.
        let shadow = shadow(layout.cell);
        let reach = if shadow == 0 { 0 } else { shadow + 1 };
        let (w, h) = (
            layout.columns * layout.cell.0 + reach,
            layout.rows.max(1) * layout.cell.1 + reach,
        );
        if w == 0 || margin >= width || margin >= height {
            return false;
        }
        let Some(pipeline) = pass.pipeline(host, format) else {
            return false;
        };
        let constants = constants((margin, margin), layout.cell, shadow);
        let target = host.rtv(Some(back), None);
        let l = &list.list;
        // SAFETY: an open list (the present's, which records nothing after
        // this but the buffer's way to the present state); live objects (the
        // pass's live as long as the presenter); a render target view made
        // just now; the shader reads only the text's cells and the atlas's
        // pictures, within the upload buffer (it clamps them to the text and
        // the printable characters, and the atlas is made of those).
        unsafe {
            l.ResourceBarrier(&[transition(
                back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            l.SetGraphicsRootSignature(&pass.root);
            l.SetPipelineState(&pipeline);
            l.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            l.SetGraphicsRootShaderResourceView(1, pass.uploads[pass.turn].buffer.GetGPUVirtualAddress());
            l.OMSetRenderTargets(1, Some(&target), false, None);
            l.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: margin as f32,
                TopLeftY: margin as f32,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            l.RSSetScissorRects(&[RECT {
                left: margin as i32,
                top: margin as i32,
                right: (margin + w).min(width) as i32,
                bottom: (margin + h).min(height) as i32,
            }]);
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            l.DrawInstanced(3, 1, 0, 0);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::glyphs::{FIRST, GLYPHS};
    use super::*;

    fn numbers(v: f64, making: u64) -> Numbers {
        Numbers {
            fps: v,
            ms: v,
            draws: v,
            dropped: v,
            making,
            keyed: [None; 3],
            submit: [v, v],
        }
    }

    /// What a run on the test PC would read.
    fn sampled() -> Sampled {
        let gb = 1u64 << 30;
        Sampled {
            up: 7 * 60 + 3,
            card: "NVIDIA GeForce RTX 5070".to_owned(),
            window: Some((1920, 1080)),
            scale: Some(0.999),
            own_upscaler: true,
            cpu: Some((11.04, 16, 0.77)),
            gpu: Some((0.87, 0.9)),
            video: Some([11 * gb + gb / 2, 5 * gb + gb / 5, 16 * gb, gb / 3]),
            ram: Some([26 * gb + gb * 4 / 10, 61 * gb + gb * 6 / 10]),
        }
    }

    /// The characters of a line as text.
    fn shown(row: &Row) -> String {
        cells(row).iter().map(|&(c, _)| c as char).collect()
    }

    /// Every line has only characters the atlas has, for small, usual,
    /// huge and broken numbers alike; with the sizes of a usual PC no line
    /// is cut at [`COLUMNS`], and there are never more lines than [`ROWS`].
    #[test]
    fn lines_fit_and_can_be_drawn() {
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
                for s in [Sampled::default(), sampled()] {
                    for keyed in [[None; 3], [Some(true), Some(false), Some(true)], [Some(false), None, None]] {
                        let n = Numbers { keyed, ..numbers(v, making) };
                        let rows = rows(&n, (3840, 2160), (v, v), &s);
                        assert!(rows.len() <= ROWS as usize);
                        for row in &rows {
                            let line = cells(row);
                            assert!(line.len() <= COLUMNS as usize);
                            assert!(
                                line.iter().all(|&(c, _)| (FIRST..FIRST + GLYPHS as u8).contains(&c)),
                                "{row:?} has a character without a picture"
                            );
                            assert!(row.label.len() < LABEL, "{row:?}");
                            if s.ram.is_some() && v.is_finite() && v.abs() < 1e5 && making < 1000 {
                                assert!(LABEL + row.value.len() <= COLUMNS as usize, "{row:?} is cut");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_lines_are_as_the_reference_has_them() {
        let n = Numbers {
            fps: 19.44,
            ms: 51.46,
            draws: 5111.4,
            dropped: 0.0,
            making: 0,
            keyed: [None; 3],
            submit: [30.08, 4.42],
        };
        let lines: Vec<String> = rows(&n, (1920, 1080), (11.9, 89.2), &sampled()).iter().map(shown).collect();
        assert_eq!(
            lines,
            [
                format!("VINA      {BUILD}  0:07:03"),
                "card      NVIDIA GeForce RTX 5070".to_owned(),
                "output    1920x1080  window 1920x1080".to_owned(),
                "render    1918x1079  (0.999)".to_owned(),
                "upscaler  the title's own temporal one".to_owned(),
                "fps       19.4   1 % low 11.9".to_owned(),
                "frame     51.5 ms   longest 89 ms".to_owned(),
                "draws     5111   pipelines due 0".to_owned(),
                "dropped   0".to_owned(),
                "CPU       game 69 % (11.0/16)  system 77 %".to_owned(),
                "submit    preparing 30.1 ms  card wait 4.4 ms".to_owned(),
                "GPU load  game 87 %  all 90 %  (3d)".to_owned(),
                "VRAM      5.2 / 11.5 GB".to_owned(),
                "RAM       26.4 / 61.6 GB".to_owned(),
            ]
        );
        let all = rows(&n, (1920, 1080), (11.9, 89.2), &sampled());
        assert_eq!((all[0].label_ink, all[0].value_ink), (BLUE, BLUE), "the first line is light blue");
        assert_eq!((all[1].label_ink, all[1].value_ink), (DIM, WHITE), "a dim label, a white value");
        assert_eq!(all[5].value_ink, RED, "below 30 fps");
        assert_eq!(all[8].value_ink, WHITE, "no draw dropped");
        assert_eq!(all[12].value_ink, WHITE, "within the budget");
        let fast = rows(&Numbers { fps: 30.0, making: 3, dropped: 2.4, ..n }, (1920, 1080), (25.0, 40.0), &sampled());
        assert_eq!(fast[5].value_ink, GREEN, "30 fps and more");
        assert_eq!(fast[7].value_ink, AMBER, "pipelines due");
        assert_eq!((fast[8].value.as_str(), fast[8].value_ink), ("2", RED), "draws dropped");
        let over = Sampled { video: Some([5 << 30, 6 << 30, 0, 0]), ..sampled() };
        assert_eq!(rows(&n, (1920, 1080), (0.0, 0.0), &over)[12].value_ink, RED, "over the budget");
        // Without the sampled lines: no card, scale, upscaler, CPU, GPU
        // load, RAM; the card's memory unknown.
        let bare: Vec<String> = rows(&n, (1920, 1080), (11.9, 89.2), &Sampled::default())
            .iter()
            .map(|row| shown(row).trim_end().to_owned())
            .collect();
        assert_eq!(
            bare,
            [
                format!("VINA      {BUILD}  0:00:00"),
                "output    1920x1080".to_owned(),
                "render    the title's own scale".to_owned(),
                "fps       19.4   1 % low 11.9".to_owned(),
                "frame     51.5 ms   longest 89 ms".to_owned(),
                "draws     5111   pipelines due 0".to_owned(),
                "dropped   0".to_owned(),
                "submit    preparing 30.1 ms  card wait 4.4 ms".to_owned(),
                "VRAM      -".to_owned(),
            ]
        );
        let keyed = Numbers { keyed: [Some(true), Some(false), None], making: 123, ..n };
        let last = rows(&keyed, (1920, 1080), (0.0, 0.0), &Sampled::default()).pop().unwrap();
        assert_eq!(shown(&last), "PIPES     123  AB F5:1 F6:0");
        // Asked to scale without the title's own upscaler: the title's pick.
        let s = Sampled { scale: Some(0.5), own_upscaler: false, ..sampled() };
        let picked = rows(&n, (1920, 1080), (0.0, 0.0), &s);
        assert_eq!(picked[3].value, "960x540  (0.500)");
        assert_eq!(picked[4].value, "the title's pick (FSR on Series S)");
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
        assert_eq!(percent(0.874), "87");
        assert_eq!(percent(1.0), "100");
        assert_eq!(percent(f64::NAN), "0");
        assert_eq!(percent(1e9), "999");
    }

    #[test]
    fn a_label_is_padded_and_a_line_cut() {
        let row = Row::new("a label too long", "x".repeat(80));
        let line = cells(&row);
        assert_eq!(line.len(), COLUMNS as usize);
        assert_eq!(&line[..LABEL - 1].iter().map(|&(c, _)| c).collect::<Vec<_>>(), b"a label t");
        assert_eq!(line[LABEL - 1], (b' ', DIM));
        assert_eq!(line[LABEL], (b'x', WHITE));
        // A letter that is not ASCII is one question mark; printable ASCII
        // is itself.
        let odd = cells(&Row::new("", "\u{e9}|#\t~".to_owned()));
        assert_eq!(odd[LABEL..].iter().map(|&(c, _)| c).collect::<Vec<_>>(), b"?|#?~");
    }

    /// The text is a character and its ink a cell, line by line in lines of
    /// [`COLUMNS`], spaces past a line's end; the widest line is counted.
    #[test]
    fn the_text_is_laid_out_as_the_shader_reads_it() {
        let rows = [
            Row::new("fps", "59.9".to_owned()).ink(GREEN),
            Row::new("", "x".repeat(80)),
        ];
        let (laid, widest) = text(&rows);
        assert_eq!(laid.len(), TEXT_BYTES);
        assert_eq!(widest, COLUMNS, "the second line, cut");
        let cell = |x: usize, y: usize| {
            let at = (y * COLUMNS as usize + x) * 2;
            (laid[at], laid[at + 1])
        };
        assert_eq!(cell(0, 0), (b'f', DIM));
        assert_eq!(cell(3, 0), (b' ', DIM), "the label's padding");
        assert_eq!(cell(LABEL, 0), (b'5', GREEN));
        assert_eq!(cell(LABEL + 4, 0), (b' ', WHITE), "past the line's end");
        assert_eq!(cell(COLUMNS as usize - 1, 1), (b'x', WHITE));
        assert_eq!(cell(0, ROWS as usize - 1), (b' ', WHITE));
        // More lines than the text has are left out.
        let many: Vec<Row> = (0..ROWS + 3).map(|i| Row::new("", i.to_string())).collect();
        assert_eq!(text(&many).0.len(), TEXT_BYTES);
        let atlas = Arc::new(glyphs::dotted(19));
        let painted = Painted::new(&many, &atlas);
        assert_eq!(painted.layout, Layout { columns: LABEL as u32 + 2, rows: ROWS, cell: (12, 18) });
        assert!(Arc::ptr_eq(&painted.atlas, &atlas));
    }

    /// Only the letters are drawn: an ink is opaque where a letter covers a
    /// pixel whole, partly so at its anti-aliased edge, and leaves the scene
    /// as it is where no letter or shadow is. No box, no outline.
    #[test]
    fn the_letters_alone_are_laid_over_the_scene() {
        for look in LOOKS {
            assert_eq!(look[3], 1.0);
        }
        // The labels are dimmer than the values, and every ink is light.
        let sum = |ink: u8| LOOKS[ink as usize][..3].iter().sum::<f32>();
        assert!(sum(DIM) < sum(WHITE));
        assert!(LOOKS.iter().all(|look| look[..3].iter().copied().fold(0.0, f32::max) >= 0.75));
        // The pipeline's blending: the ink by its cover, the scene by one
        // minus it (`blending`).
        let b = blending().RenderTarget[0];
        assert!(b.BlendEnable.as_bool());
        assert_eq!((b.SrcBlend, b.DestBlend, b.BlendOp), (D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD));
        assert_eq!(b.RenderTargetWriteMask, 7, "red, green and blue; not alpha");
        let over = |ink: u8, cover: f32, scene: f32| {
            let [red, .., alpha] = LOOKS[ink as usize];
            let alpha = alpha * cover;
            red * alpha + scene * (1.0 - alpha)
        };
        for scene in [0.0, 0.25, 0.5, 1.0] {
            assert_eq!(over(WHITE, 0.0, scene), scene, "no letter: the scene");
            assert_eq!(over(WHITE, 1.0, scene), LOOKS[WHITE as usize][0], "a letter: its ink");
            assert!((over(WHITE, 0.5, scene) - (0.95 * 0.5 + scene * 0.5)).abs() < 1e-6);
        }
    }

    #[test]
    fn the_margin_follows_the_height() {
        assert_eq!(margin(1080), 9);
        assert_eq!(margin(1079), 9);
        assert_eq!(margin(2160), 18);
        assert_eq!(margin(0), 2);
    }

    /// The text at 1080p, with the letters GDI draws, takes under a third
    /// of the picture's width and under half its height.
    #[test]
    fn the_text_fits_the_picture() {
        let atlas = Atlas::new(glyphs::em(1080));
        assert!(margin(1080) + COLUMNS * atlas.cell.0 < 1920 / 3, "{:?}", atlas.cell);
        assert!(margin(1080) + ROWS * atlas.cell.1 < 1080 / 2, "{:?}", atlas.cell);
        assert!(TEXT_BYTES + atlas.cover.len() <= UPLOAD_BYTES);
    }

    /// The root constants are as the shader's `Text` has them: the corner,
    /// the cell, the text's columns and lines, where the atlas starts, the
    /// inks, then each ink's colour and alpha.
    #[test]
    fn the_constants_are_laid_out_as_the_shader_reads_them() {
        let c = constants((9, 9), (10, 22), 1);
        assert_eq!(&c[..8], &[9, 9, 10, 22, COLUMNS, ROWS, TEXT_BYTES as u32, INKS as u32]);
        let looks: Vec<f32> = c[8..8 + 4 * INKS].iter().map(|v| f32::from_bits(*v)).collect();
        assert_eq!(looks, LOOKS.concat());
        assert_eq!(c[8 + 4 * INKS], 1);
        assert_eq!(f32::from_bits(c[8 + 4 * INKS + 1]), SHADOW_ALPHA);
        // A cbuffer's float4 array and what follows it: the shadow's words come right after the looks.
        assert!(SOURCE.contains("float4 looks[6];\n    uint shadow;\n    float shadow_alpha;\n    uint2 unused;"));
        assert!(SOURCE.contains(&format!("num32BitConstants = {}", c.len())));
        assert!(SOURCE.contains(&format!("float4 looks[{INKS}]")));
        // The printable characters, as the atlas has them.
        assert!(SOURCE.contains(&format!("clamp(byte_at(i), {}u, {}u) - {}u", FIRST, FIRST + GLYPHS as u8 - 1, FIRST)));
        assert_eq!(TEXT_BYTES, 1664);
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
}
