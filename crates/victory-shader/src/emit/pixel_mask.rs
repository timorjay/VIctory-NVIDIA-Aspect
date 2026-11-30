//! Pixel programs for draws under the console's sample mask (`OMSetSampleMaskX`), a child
//! module of the lowering so it shares the emitter's state.
//!
//! The title fades between an object's levels of detail with the sample mask: the old and
//! the new level are drawn with complementary 2x2 quad masks, a pixel of each quad more every
//! few frames. A host pipeline has no mask that changes per draw and by pixel of the quad (its
//! `SampleMask` is per sample, the same for every pixel), so draws under one take a second
//! translation of their pixel program ([`with_pixel_mask`]), made only for them: at entry it
//! discards each pixel whose place in its quad has its bit clear in a dword the host sets
//! ([`super::super::shader::USER_PIXEL_MASK`]). Every other draw keeps the first translation.
//!
//! Part 3's P9: from trustno1-coder/VIctory-NVIDIA 0938dd9 ("Sample mask: masked draws
//! discard the pixels OMSetSampleMaskX leaves out", GPL-3.0), with another fork's corrections (GPL-3.0): a program without `SV_Position` reads it from the row
//! the vertex or mesh program writes it in ([`PixelMask::position_row`]; upstream put it after
//! the program's other rows, which the host refuses to link where the vertex program writes
//! the position first), a row another input has is refused, the position is centroid beside
//! a conservative depth output as `emit` declares one, and the thread's choice goes back even
//! when the translation panics.

use super::{Attr, Bin, Cast, Input, Lower, RootType, SigElement, Val, Why, flags, pred};

/// The form of a pixel program for draws under the console's sample mask
/// ([`with_pixel_mask`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PixelMask {
    /// The row of the input signature the program reads `SV_Position` from when its own
    /// signature has none: the row the stage before it writes the position in
    /// (`emit::position_row`); `None`: after the program's other rows. The host links a pixel
    /// program's position by its row, as any other input: in another row than the vertex or
    /// mesh program's, the pipeline is refused.
    pub position_row: Option<u32>,
}

thread_local! {
    /// The form pixel programs are translated in for draws under the console's sample mask
    /// ([`with_pixel_mask`]); `None`: the plain one.
    static PIXEL_MASK: std::cell::Cell<Option<PixelMask>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` (a translation, on this thread) with pixel programs made for draws under the
/// console's sample mask, in the form `mask`: at entry each pixel whose place in its 2x2 quad
/// has its bit clear in the dword the host sets (`USER_PIXEL_MASK`) is discarded, and the
/// program loses D3D12's early depth test (`VICTORY_EARLY_DEPTH`), which would write the depth
/// of the pixels it discards. Other stages are left alone. The caller keys its cache by the
/// form (`victory-gpu`'s `shader_cache`); the translator reads no switch for it.
pub fn with_pixel_mask<R>(mask: PixelMask, f: impl FnOnce() -> R) -> R {
    /// Puts the thread's choice back, also when `f` panics (a pipeline's build is caught and
    /// its worker goes on to other programs).
    struct Back(Option<PixelMask>);
    impl Drop for Back {
        fn drop(&mut self) {
            PIXEL_MASK.set(self.0);
        }
    }
    let _back = Back(PIXEL_MASK.replace(Some(mask)));
    f()
}

/// The form this thread translates pixel programs in ([`with_pixel_mask`]); `None`: plain.
pub(in crate::emit) fn pixel_mask_form() -> Option<PixelMask> {
    PIXEL_MASK.get()
}

impl<'a> Lower<'a> {
    /// The sample mask's test at entry ([`with_pixel_mask`]): the pixel's place in its 2x2
    /// quad from `SV_Position` (an input the program is given when its signature lacks one,
    /// in the row `mask` names), its bit in the host's dword, and a discard where the bit is
    /// clear, as the program's own kills are discarded. What it computes is
    /// `shader::quad_place`.
    pub(super) fn pixel_mask(&mut self, mask: PixelMask) -> Result<(), Why> {
        self.s.flags &= !flags::EARLY_DEPTH_STENCIL;
        if !self.s.inputs.iter().any(|e| e.kind == 3) {
            let after = self.s.inputs.iter().filter_map(|e| e.row).map(|r| r + 1).max().unwrap_or(0);
            let row = mask.position_row.unwrap_or(after);
            // (Where the stage before writes the position, a pixel program linked to it reads
            // nothing else.)
            if self.s.inputs.iter().any(|e| e.row == Some(row)) {
                return Err("the row of the position the sample mask reads is another input's");
            }
            // (Centroid beside a conservative depth output, as `emit` declares a position.)
            let interp = if self.s.outputs.iter().any(|e| matches!(e.kind, 18 | 19)) { 5 } else { 4 };
            self.s.inputs.push(SigElement {
                name: "SV_Position".into(),
                index: 0,
                kind: 3,
                comp: 9,
                interp,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0,
                half: false,
            });
        }
        let entry = self.s.entry;
        let one = self.s.m.i32(1);
        let mut parity = [one; 2];
        for (c, bit) in parity.iter_mut().enumerate() {
            let Val::I32(bits) = self.input(Input::Position(c as u8)) else {
                return Err("the pixel's position for the sample mask");
            };
            let f = self.s.m.cast(entry, Cast::Bitcast, bits, self.s.t.f32);
            let i = self.s.m.cast(entry, Cast::FpToUi, f, self.s.t.i32);
            *bit = self.s.m.bin(entry, Bin::And, i, one);
        }
        let y = self.s.m.bin(entry, Bin::Shl, parity[1], one);
        let place = self.s.m.bin(entry, Bin::Or, parity[0], y);
        let word = self.host_word(RootType::Other(super::super::shader::USER_PIXEL_MASK), 0, 0);
        let kept = self.s.m.bin(entry, Bin::LShr, word, place);
        let kept = self.s.m.bin(entry, Bin::And, kept, one);
        let zero = self.s.m.i32(0);
        let kill = self.s.m.cmp(entry, pred::EQ, kept, zero);
        self.s.op(entry, "discard", Attr::NoUnwind, self.s.t.void, 82, &[kill]);
        Ok(())
    }
}
