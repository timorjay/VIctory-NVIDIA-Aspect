//! The run's numbers in a box at the top left of the picture
//! (`VICTORY_OVERLAY=1`; off by default; every build), a line each in two
//! columns, a dim label and its value:
//!
//! ```text
//! VIctory   diagnostics build  0:07:03          (light blue)
//! card      NVIDIA GeForce RTX 5070
//! output    1920x1080  window 1920x1080
//! render    1918x1079  (0.999)
//! upscaler  the title's own temporal one
//! fps       19.4   1 % low 11.9                  (red below 30, else green)
//! frame     51.5 ms   longest 89 ms
//! draws     5111   pipelines due 0               (amber while some are due)
//! CPU       game 69 % (11.0/16)  system 77 %
//! submit    preparing 30.1 ms  card wait 4.4 ms
//! busiest   victory-send                 98 %    (three lines)
//! GPU load  game 87 %  all 90 %  (3d)
//! VRAM      8.8 / 9.7 GB budget  card 10.6 / 11.9
//! RAM       26.8 GB (private 27.6)  system 49.2 / 61.6
//! dropped   0 draws a frame, no pipeline
//! shared    0.3 GB of the PC's memory
//! PIPES     12  AB F5:1 F6:0                     (with VICTORY_AB=keys,...)
//! ```
//!
//! Lines that do not apply are left out (no render scale asked: the title's
//! own; no upscaler asked for or implied: no line). The frame rate, a
//! frame's time, draws, dropped draws, the pipelines being made and the
//! submission times are the frame meter's of the last second (its line and
//! the window's caption have the same); the 1 % low (the mean of the
//! slowest 1 % of the last 10 s of frames, as a rate) and the longest frame
//! (of the last second) come from the presents' own times. Everything else
//! is read by a thread of the overlay's own ("victory-overlay", at the
//! lowest priority), once each time the meter has new numbers (once a
//! second): the process's and the system's processor time
//! (`GetProcessTimes`, `GetSystemTimes`), the three threads that used the
//! most of it since the last look (`crate::threadmeter::look`, as cores'
//! worth: 100 % is one core), the card's memory (`Host::video_memory`, as
//! the memory line has it), the process's and the PC's memory, the
//! window's size, and the card's 3D load and its memory in use by all
//! processes from Windows' performance counters (`counters.rs`;
//! `VICTORY_OVERLAY_COUNTERS=0` leaves them out). That thread also paints
//! the box; the presenting thread only takes the newest painted box when
//! it can without waiting, and copies it into an upload buffer (some
//! 57 KB once a second). So no
//! system call is made on the presenting thread for the overlay but the
//! time of each present (`Instant::now`, which the frame meter takes too).
//!
//! Each dot of the box is one of a few kinds (the background, a letter's
//! outline, a letter of an ink: [`BACK`], [`EDGE`], [`WHITE`] and on) with
//! a colour and an opacity each ([`LOOKS`]): the background is a dark grey
//! at 60 %, so the scene shows through it; a letter is opaque, ringed by
//! opaque black, so it reads on a white scene as on a black one.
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
//!   `FPS_LINE=0`), and the numbers of our frame line and more (another
//!   fork's shows the rate and the pipelines only).
//! - The box is blended over the picture, not copied onto it: another fork copies
//!   opaque pixels (`CopyTextureRegion`), and a copy cannot blend. What is
//!   painted is the box's dots, a byte each saying what the dot is, into
//!   one of [`UPLOADS`] upload buffers in turn, and every present draws
//!   one triangle over the box's corner of the swap chain's buffer, right
//!   after the title's picture was copied there, in the present's own list.
//!   Its pixel shader reads the dot under each pixel straight out of that
//!   buffer (a root shader-resource view: no descriptor heap, no texture,
//!   no copy) and gives the dot's colour and opacity ([`LOOKS`]), which the
//!   pipeline blends over the picture (source alpha, one minus source
//!   alpha; the buffer's alpha left as it is). The pipeline is made per
//!   format of the swap chain, when first needed. The colours are in the
//!   swap chain's own values, as the box's greys were.
//! - A dot is `height / 540` pixels rounded (another fork: rounded down), so the
//!   baseline's 1,079-line picture gets two, as a 1,080-line one does.
//! - It is left out while the numbers panel (`VICTORY_PANEL`, F3) is shown:
//!   that has the corner, as another fork's line leaves it to the panel.
//!
//! Off, no resource and no thread is made and nothing is recorded: the
//! frame meter looks at a switch read once, once a second, and a present
//! finds the presenter's overlay empty, twice. On, the overlay's thread is
//! made with the presenter; the first present with a painted box compiles
//! two small shaders and makes a root signature, four upload buffers of
//! some 57 KB (each takes the smallest committed size, 64 KB) and the
//! pipeline of the swap chain's format; then each present records two
//! state changes of the swap chain's buffer (copy destination to render
//! target, then render target to present in place of the copy
//! destination's) and one draw of a box of about 630 x 330 pixels at
//! 1080p, which reads its dots over the bus. Saved frames
//! (`VICTORY_CAPTURE`, `scripts\autotest.ps1 -Captures`) are read from the
//! title's picture before the box is laid on, so they never show it, and
//! A/B frame comparisons stay fair.

mod counters;
mod sample;

use std::sync::{Arc, Mutex, OnceLock};
#[cfg(feature = "diagnostics")]
use std::sync::atomic::Ordering;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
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

/// Characters in a line, those of its label column (the label and the
/// space after it), lines of the box at most, and its rim in dots.
const COLUMNS: u32 = 52;
const LABEL: usize = 10;
const ROWS: u32 = 20;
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
    /// Milliseconds a frame preparing the title's submissions on the CPU,
    /// then waiting for the card (the frame line's "preparing" and "on the
    /// GPU").
    pub(super) submit: [f64; 2],
}

/// What a dot of the box is: the background, the outline of a letter (a
/// dot not of a letter next to one, the diagonals too), or a letter of an
/// ink: white (values), dim (labels), light blue (the first line), red,
/// green and amber (a value to look at).
const BACK: u8 = 0;
const EDGE: u8 = 1;
const WHITE: u8 = 2;
const DIM: u8 = 3;
const BLUE: u8 = 4;
const RED: u8 = 5;
const GREEN: u8 = 6;
const AMBER: u8 = 7;
const KINDS: usize = 8;

/// How each kind of dot is laid over the picture: its red, green, blue (in
/// the swap chain's own values) and opacity. The background is a dark grey
/// at 60 %, so the scene shows through it; a letter and its outline are
/// opaque.
const LOOKS: [[f32; 4]; KINDS] = [
    [0.03, 0.035, 0.05, 0.6],
    [0.0, 0.0, 0.0, 1.0],
    [0.94, 0.94, 0.94, 1.0],
    [0.6, 0.62, 0.66, 1.0],
    [0.55, 0.78, 1.0, 1.0],
    [1.0, 0.36, 0.33, 1.0],
    [0.45, 0.9, 0.45, 1.0],
    [1.0, 0.76, 0.3, 1.0],
];

/// A line of the box: a label in the left column and a value after it,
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

/// What the sampling thread has read for the box, beside the frame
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
    /// The busiest threads since the last look, by name or start, and
    /// their cores' worth.
    busiest: Vec<(String, f64)>,
    /// The card's 3D engine busy, for this process and for all (0 to 1).
    gpu: Option<(f64, f64)>,
    /// The card's memory as `Host::video_memory` has it (budget and use of
    /// the card's, budget and use of the PC's shared with it).
    video: Option<[u64; 4]>,
    /// The card's memory used by all processes, and its size.
    card_memory: (Option<u64>, Option<u64>),
    /// The process's working set and private bytes, the PC's memory in use
    /// and its size.
    ram: Option<[u64; 4]>,
}

/// The build, as the first line names it.
const BUILD: &str = if cfg!(feature = "diagnostics") {
    "diagnostics build"
} else if cfg!(debug_assertions) {
    "debug build"
} else {
    "release build"
};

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

/// A share (1 is all) as whole per cents, at most three characters.
fn percent(v: f64) -> String {
    format!("{:.0}", (plain(v) * 100.0).min(999.0))
}

/// Bytes as GB (2^30) with a tenth, in at most five characters.
fn gb(bytes: u64) -> String {
    format!("{:.1}", (bytes as f64 / f64::from(1u32 << 30)).min(999.9))
}

/// The box's lines: `n` from the frame meter, `output` the swap chain's
/// size, `low` the 1 % low as a rate and `longest` the longest frame of the
/// last second in ms, `s` what the sampling thread read.
fn rows(n: &Numbers, output: (u32, u32), (low, longest): (f64, f64), s: &Sampled) -> Vec<Row> {
    let mut rows = Vec::with_capacity(ROWS as usize);
    let up = s.up;
    rows.push(Row {
        label: "VIctory".to_owned(),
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
    // The name, then the share right-aligned: " 100 %" is six characters.
    let room = COLUMNS as usize - LABEL - 6;
    for (i, (name, cores)) in s.busiest.iter().take(3).enumerate() {
        let name: String = name.chars().take(room).collect();
        let share = percent(*cores);
        rows.push(Row::new(
            if i == 0 { "busiest" } else { "" },
            format!("{name:<room$} {share:>3} %"),
        ));
    }
    if let Some((ours, all)) = s.gpu {
        rows.push(Row::new(
            "GPU load",
            format!("game {} %  all {} %  (3d)", percent(ours), percent(all)),
        ));
    }
    match s.video {
        Some([budget, used, _, _]) => {
            let card = match s.card_memory {
                (Some(all), Some(size)) => format!("  card {} / {}", gb(all), gb(size)),
                (None, Some(size)) => format!("  card {}", gb(size)),
                _ => String::new(),
            };
            rows.push(
                Row::new("VRAM", format!("{} / {} GB budget{card}", gb(used), gb(budget)))
                    .ink(if used > budget { RED } else { WHITE }),
            );
        }
        None => rows.push(Row::new("VRAM", "-".to_owned())),
    }
    if let Some([set, private, used, size]) = s.ram {
        rows.push(Row::new(
            "RAM",
            format!(
                "{} GB (private {})  system {} / {}",
                gb(set),
                gb(private),
                gb(used),
                gb(size)
            ),
        ));
    }
    // This tree's own lines, after the others.
    rows.push(Row::new(
        "dropped",
        format!("{} draws a frame, no pipeline", count(n.dropped)),
    ));
    if let Some([_, _, _, shared]) = s.video {
        rows.push(Row::new("shared", format!("{} GB of the PC's memory", gb(shared))));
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
/// padded to the label column, then the value. A character the dot letters
/// have no picture for (a byte of a name that is not ASCII too) is a
/// question mark.
fn cells(row: &Row) -> Vec<(u8, u8)> {
    let shown = |c: u8| if glyph(c) == glyph(0) { b'?' } else { c };
    let mut out: Vec<(u8, u8)> = row
        .label
        .bytes()
        .take(LABEL - 1)
        .map(|c| (shown(c), row.label_ink))
        .collect();
    out.resize(LABEL, (b' ', row.label_ink));
    out.extend(row.value.bytes().map(|c| (shown(c), row.value_ink)));
    out.truncate(COLUMNS as usize);
    out
}

/// Pixels to a dot for a picture that high: the nearest whole number of
/// 540-line steps, at least one (1080p: two, 2160p: four).
fn scale(height: u32) -> u32 {
    ((height + 270) / 540).max(1)
}

/// The size in pixels of the box of `rows` lines, a dot being `scale` of
/// them each way: the cells, without the space after the last column and
/// below the last line, and the rim around them.
const fn size(rows: u32, scale: u32) -> (u32, u32) {
    (
        (COLUMNS * CELL.0 - (CELL.0 - GLYPH.0) + 2 * RIM) * scale,
        (rows * CELL.1 - (CELL.1 - GLYPH.1) + 2 * RIM) * scale,
    )
}

/// The ink of the dot at `x`, `y` (in dots from the box's corner) of the
/// box of `grid` (lines of [`cells`]) if it is a letter's.
fn lit(grid: &[Vec<(u8, u8)>], x: u32, y: u32) -> Option<u8> {
    let (x, y) = (x.checked_sub(RIM)?, y.checked_sub(RIM)?);
    let (column, row, dx, dy) = (x / CELL.0, y / CELL.1, x % CELL.0, y % CELL.1);
    if dx >= GLYPH.0 || dy >= GLYPH.1 || column >= COLUMNS || row >= ROWS {
        return None;
    }
    let &(c, ink) = grid.get(row as usize)?.get(column as usize)?;
    ((glyph(c)[dy as usize] >> (GLYPH.0 - 1 - dx)) & 1 != 0).then_some(ink)
}

/// The largest box's size in dots (its size at a scale of one): a row of
/// its dots in the upload buffer, and its rows.
const DOTS: (u32, u32) = size(ROWS, 1);

/// Bytes of the box's dots, one each, rounded up to whole 32-bit words
/// (the shader reads words).
const DOT_BYTES: usize = ((DOTS.0 * DOTS.1) as usize).next_multiple_of(4);

// An upload buffer of the dots takes the smallest committed size, 64 KiB;
// the root constants and the view fit the root signature's 64 words.
const _: () = assert!(DOT_BYTES <= 64 << 10 && 4 + 4 * KINDS + 2 <= 64);

/// The box of `rows` as its dots, row by row ([`DOTS`]), a kind each
/// ([`BACK`], [`EDGE`], or the ink of a letter); [`DOT_BYTES`] long.
fn dots(rows: &[Row]) -> Vec<u8> {
    let grid: Vec<Vec<(u8, u8)>> = rows.iter().map(cells).collect();
    let (width, height) = (DOTS.0 as usize, DOTS.1 as usize);
    let mut ink = vec![None; width * height];
    for y in 0..height {
        for x in 0..width {
            ink[y * width + x] = lit(&grid, x as u32, y as u32);
        }
    }
    let near = |x: usize, y: usize| {
        (y.saturating_sub(1)..=(y + 1).min(height - 1))
            .any(|y| (x.saturating_sub(1)..=(x + 1).min(width - 1)).any(|x| ink[y * width + x].is_some()))
    };
    let mut out = vec![BACK; DOT_BYTES];
    for y in 0..height {
        for x in 0..width {
            out[y * width + x] = match ink[y * width + x] {
                Some(kind) => kind,
                None if near(x, y) => EDGE,
                None => BACK,
            };
        }
    }
    out
}

/// A box painted by the sampling thread: its dots ([`dots`]) and lines.
struct Painted {
    dots: Vec<u8>,
    rows: u32,
}

/// The draw's pixel shader and the root signature in it: the pixel at `p`
/// of the box (whose corner is the picture's) is the kind of its dot,
/// `scale` pixels a dot each way, as [`LOOKS`] has it. The root constants
/// are [`constants`]'.
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants = 36, b0, visibility = SHADER_VISIBILITY_PIXEL), SRV(t0, visibility = SHADER_VISIBILITY_PIXEL)"
cbuffer Box : register(b0) {
    uint scale;
    uint stride;
    uint rows;
    uint kinds;
    float4 looks[8];
};
ByteAddressBuffer dots : register(t0);
[RootSignature(RS)]
float4 paint(float4 p : SV_Position) : SV_Target {
    uint2 d = min(uint2(p.xy) / scale, uint2(stride - 1, rows - 1));
    uint i = d.y * stride + d.x;
    uint kind = (dots.Load(i & ~3u) >> ((i & 3u) * 8u)) & 0xFFu;
    return looks[min(kind, kinds - 1u)];
}
"#;

/// The root constants of the box drawn `scale` pixels a dot: as `SOURCE`'s
/// `Box` lays them out (the scale, the box's dots, the kinds, then each
/// kind's look).
fn constants(scale: u32) -> [u32; 4 + 4 * KINDS] {
    let mut c = [0; 4 + 4 * KINDS];
    c[..4].copy_from_slice(&[scale, DOTS.0, DOTS.1, KINDS as u32]);
    for (to, v) in c[4..].iter_mut().zip(LOOKS.iter().flatten()) {
        *to = v.to_bits();
    }
    c
}

/// The blending of the draw: the dot's colour by its opacity over the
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

/// What the box is drawn with, made at the first present with a painted
/// box and kept for the run: the shaders, the root signature, the upload
/// buffers of its dots and a pipeline per format of the swap chain.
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

    /// Copies a painted box's dots into the next upload, which is drawn
    /// from then on.
    fn write(&mut self, dots: &[u8]) {
        let len = dots.len().min(DOT_BYTES);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of [`DOT_BYTES`], at least `len`,
        // which the card last read three or more presents ago ([`UPLOADS`]).
        unsafe { std::ptr::copy_nonoverlapping(dots.as_ptr(), self.uploads[self.turn].1, len) };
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
    /// Lines of the box in the upload drawn from (0: none painted yet).
    rows: u32,
    /// The swap chain's size at the last draw.
    output: (u32, u32),
    /// The last present, and the times between presents since the last
    /// hand (ms).
    last: Option<Instant>,
    times: Vec<f32>,
    /// To the overlay's thread (`None`: it could not be made), and the box
    /// it painted last, until a present takes it.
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
            rows: 0,
            output: (0, 0),
            last: None,
            times: Vec::new(),
            to: sample::start(painted.clone()),
            painted,
        })
    }

    /// Counts a present, `window` the presenter's; with `numbers`, the
    /// frame meter's of the last second, hands those and the presents'
    /// times on to the overlay's thread, which paints the box anew.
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
        // (Gone if its thread ended: then the box stays as it was.)
        if !self.to.as_ref().is_some_and(|to| to.send(hand).is_ok()) {
            self.to = None;
        }
    }

    /// Records the draw of the box over `back`, a buffer of the swap chain
    /// of that size and format in the copy-destination state, at its top
    /// left corner. Whether it was drawn: then `back` is left in the
    /// render-target state, else in the copy-destination state. Nothing
    /// before the first painted box.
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
        // The newest painted box, if the overlay's thread is not painting
        // one just now (the present never waits for it).
        let fresh = self.painted.try_lock().ok().and_then(|mut slot| slot.take());
        if fresh.is_none() && self.rows == 0 {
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
            pass.write(&painted.dots);
            self.rows = painted.rows.clamp(1, ROWS);
        }
        let Some(pipeline) = pass.pipeline(host, format) else {
            return false;
        };
        let scale = scale(height);
        let (w, h) = size(self.rows, scale);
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
            busiest: vec![
                ("victory-send".to_owned(), 0.98),
                ("game.exe+0x1234".to_owned(), 0.61),
                ("a thread with a very long name that does not fit".to_owned(), 0.5),
            ],
            gpu: Some((0.87, 0.9)),
            video: Some([11 * gb + gb / 2, 5 * gb + gb / 5, 16 * gb, gb / 3]),
            card_memory: (Some(10 * gb + gb * 6 / 10), Some(12 * gb)),
            ram: Some([26 * gb + gb * 8 / 10, 27 * gb + gb * 6 / 10, 49 * gb + gb / 5, 61 * gb + gb * 6 / 10]),
        }
    }

    /// Every line has only characters with a picture, for small, usual,
    /// huge and broken numbers alike; with the sizes of a usual PC no line
    /// is cut at the box's edge, and there are never more lines than the
    /// box has.
    #[test]
    fn lines_fit_and_can_be_drawn() {
        let drawable = |c: u8| glyph(c) != glyph(0);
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
                                line.iter().all(|&(c, _)| drawable(c)),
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
        let shown: Vec<String> = rows(&n, (1920, 1080), (11.9, 89.2), &sampled())
            .iter()
            .map(|row| cells(row).iter().map(|&(c, _)| c as char).collect())
            .collect();
        assert_eq!(
            shown,
            [
                format!("VIctory   {BUILD}  0:07:03"),
                "card      NVIDIA GeForce RTX 5070".to_owned(),
                "output    1920x1080  window 1920x1080".to_owned(),
                "render    1918x1079  (0.999)".to_owned(),
                "upscaler  the title's own temporal one".to_owned(),
                "fps       19.4   1 % low 11.9".to_owned(),
                "frame     51.5 ms   longest 89 ms".to_owned(),
                "draws     5111   pipelines due 0".to_owned(),
                "CPU       game 69 % (11.0/16)  system 77 %".to_owned(),
                "submit    preparing 30.1 ms  card wait 4.4 ms".to_owned(),
                format!("busiest   {:<36}  98 %", "victory-send"),
                format!("          {:<36}  61 %", "game.exe+0x1234"),
                "          a thread with a very long name that   50 %".to_owned(),
                "GPU load  game 87 %  all 90 %  (3d)".to_owned(),
                "VRAM      5.2 / 11.5 GB budget  card 10.6 / 12.0".to_owned(),
                "RAM       26.8 GB (private 27.6)  system 49.2 / 61.6".to_owned(),
                "dropped   0 draws a frame, no pipeline".to_owned(),
                "shared    0.3 GB of the PC's memory".to_owned(),
            ]
        );
        let all = rows(&n, (1920, 1080), (11.9, 89.2), &sampled());
        assert_eq!((all[0].label_ink, all[0].value_ink), (BLUE, BLUE), "the first line is light blue");
        assert_eq!((all[1].label_ink, all[1].value_ink), (DIM, WHITE), "a dim label, a white value");
        assert_eq!(all[5].value_ink, RED, "below 30 fps");
        let fast = rows(&Numbers { fps: 30.0, making: 3, ..n }, (1920, 1080), (25.0, 40.0), &sampled());
        assert_eq!(fast[5].value_ink, GREEN, "30 fps and more");
        assert_eq!(fast[7].value_ink, AMBER, "pipelines due");
        // Without the sampled lines: no card, scale, upscaler, CPU, threads,
        // GPU load, RAM; the card's memory unknown.
        let bare: Vec<String> = rows(&n, (1920, 1080), (11.9, 89.2), &Sampled::default())
            .iter()
            .map(|row| cells(row).iter().map(|&(c, _)| c as char).collect::<String>().trim_end().to_owned())
            .collect();
        assert_eq!(
            bare,
            [
                format!("VIctory   {BUILD}  0:00:00"),
                "output    1920x1080".to_owned(),
                "render    the title's own scale".to_owned(),
                "fps       19.4   1 % low 11.9".to_owned(),
                "frame     51.5 ms   longest 89 ms".to_owned(),
                "draws     5111   pipelines due 0".to_owned(),
                "submit    preparing 30.1 ms  card wait 4.4 ms".to_owned(),
                "VRAM      -".to_owned(),
                "dropped   0 draws a frame, no pipeline".to_owned(),
            ]
        );
        let keyed = Numbers { keyed: [Some(true), Some(false), None], making: 123, ..n };
        let last = rows(&keyed, (1920, 1080), (0.0, 0.0), &Sampled::default()).pop().unwrap();
        assert_eq!(
            cells(&last).iter().map(|&(c, _)| c as char).collect::<String>(),
            "PIPES     123  AB F5:1 F6:0"
        );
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
        let odd = cells(&Row::new("", "\u{e9}|".to_owned()));
        assert_eq!(odd[LABEL..].iter().map(|&(c, _)| c).collect::<Vec<_>>(), b"???");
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
        // At 1080p under a third of the picture's width, and the largest
        // box under half its height.
        assert_eq!(size(ROWS, 2), (630, 364));
        assert_eq!(size(1, 2).1, 22);
        assert!(size(ROWS, scale(1080)).0 * 3 < 1920 && size(ROWS, scale(1080)).1 * 2 < 1080);
    }

    #[test]
    fn a_box_is_painted() {
        let rows = vec![Row::new("I", String::new()), Row::new("", " i".to_owned()).ink(RED)];
        let painted = dots(&rows);
        assert_eq!(painted.len(), DOT_BYTES);
        assert_eq!(DOT_BYTES % 4, 0, "the shader reads whole words");
        assert!(DOT_BYTES >= (DOTS.0 * DOTS.1) as usize);
        let at = |x: u32, y: u32| painted[(y * DOTS.0 + x) as usize];
        // The rim is background; the I's top row (.###.) is lit in its
        // middle, in the label's dim ink; its first dot is the outline, and
        // so is the dot above it.
        assert_eq!(at(0, 0), BACK);
        assert_eq!(at(RIM + 2, RIM), DIM);
        assert_eq!(at(RIM + 1, RIM), DIM);
        assert_eq!(at(RIM, RIM), EDGE);
        assert_eq!(at(RIM + 2, RIM - 1), EDGE);
        assert_eq!(at(RIM - 1, RIM - 1), BACK, "no dot of the I is next to it");
        assert_eq!(at(RIM - 2, RIM), BACK);
        // The small i, a line and the label column and a cell on, in red:
        // its dot (row 0, the middle).
        let column = LABEL as u32 + 1;
        assert_eq!(at(RIM + column * CELL.0 + 2, RIM + CELL.1), RED);
        assert_eq!(at(RIM + column * CELL.0 + 2, RIM + CELL.1 + 1), EDGE, "the gap under the dot");
        // Nothing past a line's end, nor in the last dot of the box.
        assert_eq!(at(RIM + (column + 1) * CELL.0 + 2, RIM + CELL.1), BACK);
        assert_eq!(at(DOTS.0 - 1, DOTS.1 - 1), BACK);
        // The words' padding past the last dot is background too.
        assert!(painted[(DOTS.0 * DOTS.1) as usize..].iter().all(|d| *d == BACK));
    }

    /// The background lets 40 % of the scene through; a letter and its
    /// outline none: a letter is its ink and its outline black over any
    /// scene.
    #[test]
    fn the_background_is_seen_through_and_the_letters_not() {
        assert_eq!(LOOKS[BACK as usize][3], 0.6);
        assert_eq!(LOOKS[EDGE as usize], [0.0, 0.0, 0.0, 1.0], "opaque black");
        for kind in WHITE..KINDS as u8 {
            assert_eq!(LOOKS[kind as usize][3], 1.0, "kind {kind} is opaque");
        }
        // The labels are dimmer than the values.
        assert!(LOOKS[DIM as usize][..3].iter().sum::<f32>() < LOOKS[WHITE as usize][..3].iter().sum::<f32>());
        // The pipeline's blending: the dot's colour by its alpha, the scene
        // by one minus it (`blending`).
        let b = blending().RenderTarget[0];
        assert!(b.BlendEnable.as_bool());
        assert_eq!((b.SrcBlend, b.DestBlend, b.BlendOp), (D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD));
        assert_eq!(b.RenderTargetWriteMask, 7, "red, green and blue; not alpha");
        let over = |kind: u8, scene: f32| {
            let [red, .., alpha] = LOOKS[kind as usize];
            red * alpha + scene * (1.0 - alpha)
        };
        for scene in [0.0, 0.25, 0.5, 1.0] {
            assert_eq!(over(WHITE, scene), LOOKS[WHITE as usize][0]);
            assert_eq!(over(EDGE, scene), 0.0);
            assert!((over(BACK, scene) - (0.03 * 0.6 + scene * 0.4)).abs() < 1e-6);
        }
    }

    /// Every dot of a letter is its ink, and every dot next to one (its
    /// outline) opaque black; every other dot is the background.
    #[test]
    fn letters_and_their_outlines_are_opaque() {
        let rows = vec![
            Row::new("fps", "59.9  FRAME 16.7 ms".to_owned()).ink(GREEN),
            Row::new("8", "8".repeat(COLUMNS as usize)),
            Row::new("", String::new()),
            Row::new("W.M/-*", "PIPELINES being made 123 %'".to_owned()),
        ];
        let grid: Vec<Vec<(u8, u8)>> = rows.iter().map(cells).collect();
        let painted = dots(&rows);
        let (width, height) = DOTS;
        for y in 0..height {
            for x in 0..width {
                let near = (y.saturating_sub(1)..=(y + 1).min(height - 1))
                    .any(|y| (x.saturating_sub(1)..=(x + 1).min(width - 1)).any(|x| lit(&grid, x, y).is_some()));
                let want = match lit(&grid, x, y) {
                    Some(ink) => ink,
                    None if near => EDGE,
                    None => BACK,
                };
                assert_eq!(painted[(y * width + x) as usize], want, "the dot at {x}, {y}");
            }
        }
        // The outline fits inside the rim: the box's outer ring of dots is
        // background whatever the text.
        let ring = |x: u32, y: u32| painted[(y * width + x) as usize];
        for x in 0..width {
            assert_eq!(ring(x, 0), BACK);
            assert_eq!(ring(x, height - 1), BACK);
        }
        for y in 0..height {
            assert_eq!(ring(0, y), BACK);
            assert_eq!(ring(width - 1, y), BACK);
        }
    }

    /// The root constants are as the shader's `Box` has them: the scale,
    /// the box's dots, the kinds, then each kind's colour and alpha.
    #[test]
    fn the_constants_are_laid_out_as_the_shader_reads_them() {
        let c = constants(2);
        assert_eq!(&c[..4], &[2, DOTS.0, DOTS.1, KINDS as u32]);
        let looks: Vec<f32> = c[4..].iter().map(|v| f32::from_bits(*v)).collect();
        assert_eq!(looks, LOOKS.concat());
        assert_eq!(DOTS, (315, 182));
        assert!(SOURCE.contains(&format!("num32BitConstants = {}", c.len())));
        assert!(SOURCE.contains(&format!("float4 looks[{KINDS}]")));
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

    /// A lit dot of the largest box lies inside it, so none is cut off: the
    /// last column's and the last line's dots are within it.
    #[test]
    fn the_last_cell_is_inside_the_box() {
        let full: Vec<Vec<(u8, u8)>> = (0..ROWS).map(|_| vec![(b'8', WHITE); COLUMNS as usize]).collect();
        let (width, height) = size(ROWS, 1);
        let last = (RIM + (COLUMNS - 1) * CELL.0, RIM + (ROWS - 1) * CELL.1);
        // The 8's top row is lit in its middle three dots, its bottom row too.
        assert!(lit(&full, last.0 + 1, last.1).is_some());
        assert!(lit(&full, last.0 + 3, last.1 + GLYPH.1 - 1).is_some());
        assert_eq!(
            (last.0 + GLYPH.0 + RIM, last.1 + GLYPH.1 + RIM),
            (width, height)
        );
        // Past the last column and the last line nothing is lit.
        assert!(lit(&full, width, RIM).is_none());
        assert!(lit(&full, RIM, height).is_none());
        // A box of fewer lines ends below its last line, as the largest does.
        let (_, three) = size(3, 1);
        assert_eq!(three, RIM + 2 * CELL.1 + GLYPH.1 + RIM);
    }
}
