//! The overlay's letters: a font Windows has, drawn by GDI into an atlas of
//! the printable ASCII characters (space to tilde), each in a cell of the
//! same size, a byte a pixel saying how much of the pixel the letter covers
//! (0 none, 255 all; grey anti-aliasing, `ANTIALIASED_QUALITY`).
//!
//! The font is Consolas in bold, a fixed-pitch face every Windows since
//! Vista has, so the overlay's two columns line up; bold so that the
//! letters hold on a busy scene without a box or an outline. Its size
//! follows the picture's height ([`em`]: 19 pixels at 1080 lines). The
//! atlas is made on the overlay's own thread (`sample.rs`), once, and again
//! only when that size changes; no font data is in the repository. Where
//! GDI cannot draw it (no device context, no font, a cell too large) the
//! atlas is made of the dot letters (`super::super::font`) instead, a dot
//! being a square of pixels, as the overlay was before.

use super::super::font::{CELL, GLYPH, glyph};

/// The first character of the atlas, and how many it has (space to tilde).
pub(super) const FIRST: u8 = b' ';
pub(super) const GLYPHS: u32 = 95;

/// Bytes an atlas may take (it is copied into upload buffers of this much
/// beside the text): the bold font's cells up to [`em`]'s largest size,
/// and the dot letters' at six pixels a dot, fit.
pub(super) const ATLAS_BYTES: usize = 192 << 10;

/// The letters' size, the font's em in pixels, for a picture `height`
/// lines high: 19 at 1080 lines (and the baseline's 1,079), in proportion
/// to the height, from 10 to 48.
pub(super) fn em(height: u32) -> u32 {
    ((u64::from(height) * 19 + 540) / 1080).clamp(10, 48) as u32
}

/// The atlas: [`GLYPHS`] cells of `cell` pixels (wide, high), from
/// [`FIRST`] on, top to bottom, each its rows of a byte a pixel.
#[derive(Debug)]
pub(super) struct Atlas {
    /// The size it was made for ([`em`]).
    pub(super) em: u32,
    pub(super) cell: (u32, u32),
    pub(super) cover: Vec<u8>,
}

impl Atlas {
    /// The atlas of the font at `em` pixels, or of the dot letters if GDI
    /// cannot draw it.
    pub(super) fn new(em: u32) -> Atlas {
        drawn(em).filter(|atlas| atlas.cover.len() <= ATLAS_BYTES).unwrap_or_else(|| {
            tracing::warn!(em, "the overlay (VICTORY_OVERLAY) cannot draw its font: dot letters instead");
            dotted(em)
        })
    }

    /// How much of the pixel at `x`, `y` of `c`'s cell its letter covers.
    #[cfg(test)]
    pub(super) fn at(&self, c: u8, x: u32, y: u32) -> u8 {
        let g = u32::from(c - FIRST);
        self.cover[((g * self.cell.1 + y) * self.cell.0 + x) as usize]
    }
}

/// The dot letters as an atlas for letters of `em` pixels: a dot is a square
/// of about an eighth of that (19: two pixels), 1 to 6.
pub(super) fn dotted(em: u32) -> Atlas {
    let scale = ((em + 4) / 8).clamp(1, 6);
    let cell = (CELL.0 * scale, CELL.1 * scale);
    let mut cover = vec![0u8; (cell.0 * cell.1 * GLYPHS) as usize];
    for g in 0..GLYPHS {
        let rows = glyph(FIRST + g as u8);
        for y in 0..cell.1 {
            for x in 0..cell.0 {
                let (dx, dy) = (x / scale, y / scale);
                if dx < GLYPH.0 && dy < GLYPH.1 && (rows[dy as usize] >> (GLYPH.0 - 1 - dx)) & 1 != 0 {
                    cover[((g * cell.1 + y) * cell.0 + x) as usize] = 0xFF;
                }
            }
        }
    }
    Atlas { em, cell, cover }
}

/// The atlas of Consolas, bold, at `em` pixels, drawn by GDI in white on
/// black into a bitmap of our own; `None` if it cannot be.
fn drawn(em: u32) -> Option<Atlas> {
    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontW, DEFAULT_CHARSET, DeleteDC,
        DeleteObject, FF_MODERN, FIXED_PITCH, FW_BOLD, OUT_TT_PRECIS, SelectObject,
    };
    use windows::core::w;
    // SAFETY: a memory device context of our own, made, used on this thread
    // and deleted here; the font made here, selected into it while drawing,
    // then put back and deleted.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let font = CreateFontW(
            -(em as i32),
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            u32::from(FIXED_PITCH.0 | FF_MODERN.0),
            w!("Consolas"),
        );
        let atlas = if font.is_invalid() {
            None
        } else {
            let before = SelectObject(dc, font.into());
            let atlas = letters(dc, em);
            SelectObject(dc, before);
            let _ = DeleteObject(font.into());
            atlas
        };
        let _ = DeleteDC(dc);
        atlas
    }
}

/// Draws the atlas with the font selected into `dc`, a memory device
/// context of this thread: a cell is the advance of a digit wide and the
/// font's height high; each character drawn at its cell's top left.
fn letters(dc: windows::Win32::Graphics::Gdi::HDC, em: u32) -> Option<Atlas> {
    use windows::Win32::Foundation::{COLORREF, SIZE};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, GdiFlush,
        GetTextExtentPoint32W, GetTextMetricsW, OPAQUE, SelectObject, SetBkColor, SetBkMode, SetTextColor,
        TEXTMETRICW, TextOutW,
    };
    let mut advance = SIZE::default();
    let mut metrics = TEXTMETRICW::default();
    // SAFETY: a live device context, into structures of ours.
    let measured = unsafe {
        GetTextExtentPoint32W(dc, &[u16::from(b'0')], &mut advance).as_bool()
            && GetTextMetricsW(dc, &mut metrics).as_bool()
    };
    if !measured || !(1..=64).contains(&advance.cx) || !(1..=128).contains(&metrics.tmHeight) {
        return None;
    }
    let cell = (advance.cx as u32, metrics.tmHeight as u32);
    let (width, height) = (cell.0, cell.1 * GLYPHS);
    // Four bytes a pixel (blue, green, red, unused), rows from the top.
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: a description of ours; the bitmap's memory comes back in
    // `bits`.
    let bitmap = unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    // SAFETY: the bitmap is ours, selected into our device context while
    // the letters are drawn and read (after GDI's queue is flushed), then
    // put back and deleted; its memory is `width` x `height` pixels of four
    // bytes, rows without padding (a row of four-byte pixels is whole
    // words).
    unsafe {
        let cover = if bits.is_null() {
            None
        } else {
            let before = SelectObject(dc, bitmap.into());
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            SetBkColor(dc, COLORREF(0));
            SetBkMode(dc, OPAQUE);
            for g in 0..GLYPHS {
                let _ = TextOutW(dc, 0, (g * cell.1) as i32, &[u16::from(FIRST) + g as u16]);
            }
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
            // Grey anti-aliasing gives the three colours alike.
            let cover = pixels.chunks_exact(4).map(|p| p[0].max(p[1]).max(p[2])).collect();
            SelectObject(dc, before);
            Some(cover)
        };
        let _ = DeleteObject(bitmap.into());
        cover.map(|cover| Atlas { em, cell, cover })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_follows_the_height() {
        assert_eq!(em(1080), 19);
        assert_eq!(em(1079), 19, "the baseline's picture, drawn one line short");
        assert_eq!(em(720), 13);
        assert_eq!(em(1440), 25);
        assert_eq!(em(2160), 38);
        assert_eq!(em(0), 10);
        assert_eq!(em(540), 10);
        assert_eq!(em(u32::MAX), 48);
    }

    /// The dot letters' atlas: every size fits, an I is lit where its dots
    /// are, a space is empty.
    #[test]
    fn the_dot_letters_make_an_atlas() {
        for em in 10..=48 {
            let atlas = dotted(em);
            assert_eq!(atlas.cover.len(), (atlas.cell.0 * atlas.cell.1 * GLYPHS) as usize);
            assert!(atlas.cover.len() <= ATLAS_BYTES, "{em}");
        }
        let atlas = dotted(19);
        assert_eq!(atlas.cell, (12, 18), "two pixels a dot");
        // The I's top row is .###.: its middle dot lit, its first not.
        assert_eq!(atlas.at(b'I', 4, 0), 0xFF);
        assert_eq!(atlas.at(b'I', 5, 1), 0xFF);
        assert_eq!(atlas.at(b'I', 0, 0), 0);
        assert!((0..18).all(|y| (0..12).all(|x| atlas.at(b' ', x, y) == 0)));
        assert_eq!(atlas.at(b'~', 11, 17), 0, "the last character's last pixel");
    }

    /// GDI draws the font: a cell of about the font's size, every character
    /// but the space has some ink, a space none, and the edges of letters
    /// are anti-aliased (covered in part). The largest size fits.
    #[test]
    fn the_font_is_drawn_anti_aliased() {
        let atlas = drawn(19).expect("GDI draws the font");
        assert_eq!(atlas.em, 19);
        assert!((8..=14).contains(&atlas.cell.0) && (18..=28).contains(&atlas.cell.1), "{:?}", atlas.cell);
        assert_eq!(atlas.cover.len(), (atlas.cell.0 * atlas.cell.1 * GLYPHS) as usize);
        let ink = |c: u8| {
            (0..atlas.cell.1)
                .flat_map(|y| (0..atlas.cell.0).map(move |x| (x, y)))
                .map(|(x, y)| atlas.at(c, x, y))
                .collect::<Vec<u8>>()
        };
        assert!(ink(b' ').iter().all(|&c| c == 0));
        for c in b'!'..=b'~' {
            assert!(ink(c).iter().any(|&v| v > 0x40), "{} has ink", c as char);
        }
        assert!(ink(b'M').iter().any(|&v| v >= 0xF0), "a stroke covers whole pixels");
        assert!(ink(b'O').iter().any(|&v| v > 0 && v < 0xFF), "its edges are anti-aliased");
        let largest = Atlas::new(em(u32::MAX));
        assert!(largest.cover.len() <= ATLAS_BYTES);
        assert_eq!(largest.em, 48);
    }
}
