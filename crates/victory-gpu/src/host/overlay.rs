//! The run's numbers in a small box at the top left of the picture
//! (`VICTORY_OVERLAY=1`; off by default; every build): the frame rate and
//! a frame's time as the window's caption has them, draws a frame and those
//! dropped without a host pipeline, the time a frame spent preparing
//! submissions on the CPU and waiting for the GPU, the card's memory in use
//! of the system's budget, and how many host pipelines are still being made
//! (while there are, frames wait for them and what they draw is missing).
//! White dot letters on a black box, so that they read on bright and dark
//! scenes alike.
//!
//! Ported from another fork (GPL-3.0, as this): its frame-rate line
//! at the top of the picture (`gpu/src/host/menu.rs` `fps_line`,
//! NotRexed, from
//! trustno1-coder/VIctory-NVIDIA 22c6be2; "SHADERS COMPILING: n LEFT"), drawn as its stats panel is
//! (`host/panel.rs`, which this tree has too: `super::panel`), and that
//! panel's pipeline count (TheGeogeo,
//! `host/frametime.rs`). How it draws is theirs: the text is painted on the
//! CPU into a buffer the card can read, once a second when the frame meter
//! has new numbers, and every present copies that box onto the swap chain's
//! buffer (`CopyTextureRegion`) right after the title's picture was copied
//! there, in the present's own list. No pipeline, shader, descriptor or
//! render target of ours. What differs from another fork:
//! - Its own switch, off by default (another fork's line is on unless
//!   `FPS_LINE=0`), and the numbers of our frame line (another fork's shows
//!   the rate and the pipelines only).
//! - The box is copied straight out of the upload buffers (one of
//!   [`UPLOADS`] in turn), not through a buffer in the card's memory: no
//!   copy and no state changes of ours, at the cost of the card reading
//!   some 170 KB over the bus a frame (1080p).
//! - A dot is `height / 540` pixels rounded (another fork: rounded down), so the
//!   baseline's 1,079-line picture gets two, as a 1,080-line one does.
//! - It is left out while the numbers panel (`VICTORY_PANEL`, F3) is shown:
//!   that has the corner, as another fork's line leaves it to the panel.
//!
//! Off, no resource is made and nothing is recorded: the frame meter looks
//! at a switch read once, once a second, and a present finds the
//! presenter's overlay empty, twice. On, the presenting
//! thread paints some 10,000 dots once a second, and each present records
//! one copy of a box of about 414 x 94 pixels at 1080p. Saved frames
//! (`VICTORY_CAPTURE`, `scripts\autotest.ps1 -Captures`) are read from the
//! title's picture before the box is laid on, so they never show it, and
//! A/B frame comparisons stay fair.

use std::sync::OnceLock;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::font::{CELL, GLYPH, colours, glyph};
use super::{Host, HostList};

/// Whether the overlay is shown (`VICTORY_OVERLAY`: on when set and not `0`).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_OVERLAY"))
}

/// Characters in a line and lines of the box, and its rim in dots.
const COLUMNS: u32 = 34;
const ROWS: u32 = 5;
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
    /// Milliseconds preparing submissions on the CPU, then waiting for the
    /// GPU (`super::SUBMISSION_US`).
    pub(super) cpu: f64,
    pub(super) gpu: f64,
    /// Host pipelines queued and not made yet (`crate::pipeline::making`).
    pub(super) making: u64,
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
        format!("CPU PREP {}  GPU WAIT {} MS", tenths(n.cpu), tenths(n.gpu)),
        match memory {
            Some([budget, used, _, shared]) => {
                format!("VRAM {}/{} GB  SHARED {}", gb(used), gb(budget), gb(shared))
            }
            None => "VRAM -".to_owned(),
        },
        format!("PIPELINES BEING MADE {}", count(n.making as f64)),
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

/// The box of `lines` as rows of `pitch` bytes, in the pixels of
/// `colours` (black, white).
fn painted(lines: &[String], scale: u32, colours: [&[u8]; 2], pitch: usize) -> Vec<u8> {
    let (width, height) = size(scale);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height / scale {
        let top = pitch * (y * scale) as usize;
        for x in 0..width / scale {
            let colour = colours[usize::from(lit(lines, x, y))];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        // The dot row's other pixel rows are the same.
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

/// The upload buffers of a box of one format and scale.
struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    /// The upload painted last, the one copied from.
    turn: usize,
}

// SAFETY: free-threaded resources, and their memory only written under the
// presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(scale);
        let pitch = (width * colours(format)?[0].len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS)
            .map(|_| host.upload_buffer(bytes))
            .collect::<Option<Vec<_>>>()?;
        Some(Buffers {
            format,
            scale,
            pitch,
            uploads,
            turn: 0,
        })
    }

    fn write(&mut self, lines: &[String]) {
        let Some(colours) = colours(self.format) else {
            return;
        };
        let picture = painted(lines, self.scale, colours, self.pitch as usize);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size (pitch times
        // the box's height), which the card last read three or more
        // presents ago ([`UPLOADS`]).
        unsafe {
            std::ptr::copy_nonoverlapping(
                picture.as_ptr(),
                self.uploads[self.turn].1,
                picture.len(),
            )
        };
    }
}

/// The overlay of a presenter; there is none while it is off.
pub(super) struct Overlay {
    lines: Vec<String>,
    /// `lines` are not painted into an upload yet.
    changed: bool,
    buffers: Option<Buffers>,
    /// No buffers could be made, or the format has no colours: not drawn.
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
            buffers: None,
            failed: false,
        })
    }

    /// The frame meter's numbers of the last second, with the card's memory
    /// now.
    pub(super) fn numbers(&mut self, n: &Numbers, memory: Option<[u64; 4]>) {
        self.lines = text(n, memory).into();
        self.changed = true;
    }

    /// Records the copy of the box onto `back`, a buffer of the swap chain
    /// of that size and format in the copy-destination state, at its top
    /// left corner. Nothing before the first numbers.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if self.lines.is_empty() || self.failed {
            return;
        }
        // The numbers panel has the corner while it is shown.
        #[cfg(feature = "diagnostics")]
        if super::panel::shown().load(Ordering::Relaxed) {
            return;
        }
        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = scale(height);
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.format, b.scale) != (format, scale))
        {
            // What the card may still read stays: a picture's size or format
            // changes once or twice in a run.
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale);
            self.failed = self.buffers.is_none();
            if self.failed {
                tracing::warn!(
                    format = format.0,
                    scale,
                    "the overlay (VICTORY_OVERLAY) cannot be drawn: no upload buffers or no colours for this format"
                );
            }
            self.changed = true;
        }
        let Some(buffers) = &mut self.buffers else {
            return;
        };
        if std::mem::take(&mut self.changed) {
            buffers.write(&self.lines);
        }
        let (w, h) = size(scale);
        // SAFETY: an open list and live resources; the footprint lies within
        // the upload buffer and the box within the back buffer.
        unsafe {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.uploads[buffers.turn].0),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: buffers.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w.min(width),
                bottom: h.min(height),
                back: 1,
            };
            list.list
                .CopyTextureRegion(&to, 0, 0, 0, &from, Some(&part));
        }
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
            cpu: v,
            gpu: v,
            making,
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
                    for line in text(&numbers(v, making), memory) {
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

    #[test]
    fn numbers_are_formatted_as_the_caption_has_them() {
        let n = Numbers {
            fps: 59.94,
            ms: 16.68,
            draws: 3412.4,
            dropped: 0.0,
            cpu: 4.06,
            gpu: 2.0,
            making: 123,
        };
        let gb = 1u64 << 30;
        let memory = Some([11 * gb + gb / 2, 5 * gb + gb / 5, 16 * gb, gb / 3]);
        assert_eq!(
            text(&n, memory),
            [
                "FPS 59.9  FRAME 16.7 MS",
                "DRAWS 3412  DROPPED 0",
                "CPU PREP 4.1  GPU WAIT 2.0 MS",
                "VRAM 5.2/11.5 GB  SHARED 0.3",
                "PIPELINES BEING MADE 123",
            ]
        );
        assert_eq!(text(&n, None)[3], "VRAM -");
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
        assert_eq!(size(2), (414, 94));
        assert!(size(scale(1080)).0 * 4 < 1920 && size(scale(1080)).1 * 10 < 1080);
    }

    #[test]
    fn a_box_is_painted() {
        let lines = vec!["I".to_owned(), " i".to_owned()];
        for scale in [1, 2, 4] {
            let (width, height) = size(scale);
            let pitch = (width * 4).next_multiple_of(256) as usize;
            let colours = colours(DXGI_FORMAT_R10G10B10A2_UNORM).unwrap();
            let picture = painted(&lines, scale, colours, pitch);
            assert_eq!(picture.len(), pitch * height as usize);
            let at = |x: u32, y: u32| &picture[y as usize * pitch + x as usize * 4..][..4];
            // The rim is black, the first letter's top row lit in its middle.
            assert_eq!(at(0, 0), colours[0]);
            assert_eq!(at((RIM + 2) * scale, RIM * scale), colours[1]);
            assert_eq!(
                at((RIM + 2) * scale + scale - 1, RIM * scale + scale - 1),
                colours[1]
            );
            assert_eq!(at(RIM * scale, RIM * scale), colours[0]);
            // Small letters are shown as capitals, a line and a cell on.
            assert_eq!(
                at((RIM + CELL.0 + 2) * scale, (RIM + CELL.1) * scale),
                colours[1]
            );
            // Nothing past a line's end, nor in the last pixel of the box.
            assert_eq!(
                at((RIM + CELL.0 * 2 + 2) * scale, (RIM + CELL.1) * scale),
                colours[0]
            );
            assert_eq!(at(width - 1, height - 1), colours[0]);
        }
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
