//! The dot letters the numbers panel (`panel.rs`, diagnostics builds)
//! writes with, and the pixels it paints them in. The overlay
//! (`overlay.rs`, every build) draws a font Windows has, and these letters
//! only where GDI cannot draw that (`overlay/glyphs.rs`).
//!
//! Ported from another fork (GPL-3.0, as this): the table and the
//! colours were taken out of the panel into `gpu/src/host/font.rs`
//! by NotRexed ("the F1 settings
//! menu in every build, and a frame-rate line at the top of the picture"),
//! which names trustno1-coder/VIctory-NVIDIA 22c6be2 as its source; the
//! letters after the space (`>` to `?`) are that commit's. Here the table
//! moved out of `panel.rs` the same way, so that the overlay, which is in
//! every build, has it.

#[cfg(any(test, feature = "diagnostics"))]
use windows::Win32::Graphics::Dxgi::Common::*;

/// A character's dots, wide and high.
pub(super) const GLYPH: (u32, u32) = (5, 7);
/// A character's cell: its dots, with a dot of space beside them and two
/// below.
pub(super) const CELL: (u32, u32) = (6, 9);

/// Seven rows of five dots, the leftmost the highest bit. Small letters
/// have pictures of their own (the overlay's stand-in letters use them; the
/// numbers panel makes its letters capitals); a character without a picture
/// is a box.
#[rustfmt::skip]
pub(super) const fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00010, 0b00100, 0b00100, 0b00100],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b'A' => [0b00100, 0b01010, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b11001, 0b10101, 0b10011, 0b10011, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b' ' => [0; 7],
        b'>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        b'<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        b'*' => [0, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0],
        b':' => [0, 0b01100, 0b01100, 0, 0b01100, 0b01100, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        b',' => [0, 0, 0, 0, 0b01100, 0b00100, 0b01000],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b'a' => [0, 0, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111],
        b'b' => [0b10000, 0b10000, 0b10110, 0b11001, 0b10001, 0b10001, 0b11110],
        b'c' => [0, 0, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110],
        b'd' => [0b00001, 0b00001, 0b01101, 0b10011, 0b10001, 0b10001, 0b01111],
        b'e' => [0, 0, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        b'f' => [0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000],
        b'g' => [0, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        b'h' => [0b10000, 0b10000, 0b10110, 0b11001, 0b10001, 0b10001, 0b10001],
        b'i' => [0b00100, 0, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'j' => [0b00010, 0, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100],
        b'k' => [0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010],
        b'l' => [0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'm' => [0, 0, 0b11010, 0b10101, 0b10101, 0b10001, 0b10001],
        b'n' => [0, 0, 0b10110, 0b11001, 0b10001, 0b10001, 0b10001],
        b'o' => [0, 0, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        b'p' => [0, 0, 0b11110, 0b10001, 0b11110, 0b10000, 0b10000],
        b'q' => [0, 0, 0b01101, 0b10011, 0b01111, 0b00001, 0b00001],
        b'r' => [0, 0, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000],
        b's' => [0, 0, 0b01110, 0b10000, 0b01110, 0b00001, 0b11110],
        b't' => [0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110],
        b'u' => [0, 0, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101],
        b'v' => [0, 0, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'w' => [0, 0, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010],
        b'x' => [0, 0, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001],
        b'y' => [0, 0, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        b'z' => [0, 0, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111],
        b'%' => [0b11000, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b00011],
        b'\'' => [0b01100, 0b00100, 0b01000, 0, 0, 0, 0],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

/// Whether `c` (made a capital) has a picture of its own, not the box.
#[cfg(test)]
pub(super) fn drawable(c: u8) -> bool {
    glyph(c.to_ascii_uppercase()) != glyph(0)
}

/// The bytes of a black and a white pixel of a swap chain's format (the
/// formats `super::swap_format` gives), which the numbers panel copies its
/// box in (the overlay draws its letters blended, and has no use for them).
#[cfg(any(test, feature = "diagnostics"))]
pub(super) fn colours(format: DXGI_FORMAT) -> Option<[&'static [u8]; 2]> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => [&[0, 0, 0, 0xFF], &[0xFF; 4]],
        DXGI_FORMAT_R10G10B10A2_UNORM => [&[0, 0, 0, 0xC0], &[0xFF; 4]],
        // Halves of 0 and 1.
        DXGI_FORMAT_R16G16B16A16_FLOAT => [
            &[0, 0, 0, 0, 0, 0, 0, 0x3C],
            &[0, 0x3C, 0, 0x3C, 0, 0x3C, 0, 0x3C],
        ],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character with a picture fits the five dots, and no two of them
    /// look alike (nor like the box of those without one).
    #[test]
    fn the_pictures_fit_and_differ() {
        let all: Vec<u8> = (b'0'..=b'9')
            .chain(b'A'..=b'Z')
            .chain(*b"./- ><*:_=()+,!?%'")
            .chain(b'a'..=b'z')
            .collect();
        for (i, a) in all.iter().enumerate() {
            assert!(drawable(*a), "{} has a picture", *a as char);
            assert!(
                glyph(*a).iter().all(|row| row >> GLYPH.0 == 0),
                "{} fits",
                *a as char
            );
            for b in &all[i + 1..] {
                assert_ne!(glyph(*a), glyph(*b), "{} {}", *a as char, *b as char);
            }
        }
        assert_ne!(glyph(b'm'), glyph(b'M'), "small letters have pictures of their own");
        for c in [b'#', b'|', 0xE9] {
            assert!(!drawable(c), "{c:#x} has no picture");
        }
    }

    /// A few pictures by hand, so that a slipped row shows.
    #[test]
    fn some_pictures_are_as_drawn() {
        assert_eq!(glyph(b'1'), [4, 12, 4, 4, 4, 4, 14]);
        assert_eq!(glyph(b'.'), [0, 0, 0, 0, 0, 12, 12]);
        assert_eq!(glyph(b'-')[3], 31);
        assert_eq!(glyph(b' '), [0; 7]);
        assert_eq!(glyph(b'l'), [12, 4, 4, 4, 4, 4, 14]);
        assert_eq!(glyph(b'%')[0], 24);
    }

    /// Each format's two pixels are as wide as one of its pixels, and differ.
    #[test]
    fn colours_are_a_pixel_wide() {
        for (format, bytes) in [
            (DXGI_FORMAT_R8G8B8A8_UNORM, 4),
            (DXGI_FORMAT_B8G8R8A8_UNORM, 4),
            (DXGI_FORMAT_R10G10B10A2_UNORM, 4),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8),
        ] {
            let [black, white] = colours(format).unwrap();
            assert_eq!((black.len(), white.len()), (bytes, bytes));
            assert_ne!(black, white);
        }
        assert!(colours(DXGI_FORMAT_R32G32B32A32_FLOAT).is_none());
    }
}
