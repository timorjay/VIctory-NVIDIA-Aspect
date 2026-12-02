//! An image store of one word put together from bit fields and written to all four channels,
//! stored as that word, bit for bit (`VICTORY_PACKED_WORD_STORE`, [`packed_word_store`]; off
//! by default).
//!
//! The title packs light as R9G9B9E5 into R32_UINT images with compute programs (the temporal
//! resolves; `victory-gpu`'s `ambient/hold.rs` names them): the program assembles the word
//! from its bit fields (`v_lshl_or_b32`, `v_or3_b32`, `v_bfi_b32`...), copies it into the four
//! data VGPRs and stores all four channels; the console writes the word's bits into the
//! integer image. This tree takes an image store's data as floats whatever the image holds
//! (`textureStore.f32` into a float view of the title's R32_UINT one), so a word whose bits
//! read as a NaN is lost: the NaN scrub makes it 0 (`VICTORY_NAN_SCRUB` modes 1 and 3; the
//! launcher runs 3), and through the float store NVIDIA wrote such words as 0 too (Saul5662,
//! 30 Nov). In R9G9B9E5 that is a shared exponent of 15 or 31 with blue's top four bits set:
//! bright white and blue near 1.0, the light's most common range. A black texel in a resolved
//! history stays and spreads (the depth of field blurred them into black splotches on a
//! white hoodie in the opening).
//!
//! With the switch such a store is a `textureStore.i32` of the word into an unsigned view, as
//! the store of one channel into a counter texture is: no float, no scrub. Only a store whose
//! four channels are the same value, made by a bit-field assembly ([`ASSEMBLY`]) through plain
//! `v_mov_b32` copies, is taken: that is integer data for a 32-bit integer view, whatever the
//! program does elsewhere. Every other store is as before (floats, scrubbed by its mode).
//!
//! Which programs (2 Dec, a textual scan of the disassembly of the 2,764 precompiled
//! programs of the test cache, the same rule): 160 have such a store. Besides the
//! reflections' and the diffuse light's temporal resolves (`CS_TemporalResolve2_Opaque_*`,
//! `CS_TemporalResolve1_Alpha`, `CS_BilateralBlurAndUpdateHistory`,
//! `CS_ScreenProbes_TemporalResolve*`): the clouds' reconstruction of their raymarch
//! (`CS_ReconstructRaymarchClassifiedFull`/`NoAlpha`, `CS_ReconstructRaymarch_Low`/`_High`: three
//! R9G9B9E5 words to 720x404 R32_UINT images, read back as R9G9B9E5) and their multiple
//! scattering (`CS_CloudMultiScatteringCache*`), the sky view, the scene colour's temporal
//! resolves and `CS_TAA2_Resolve`, shadow traces and denoisers. A lit cloud whose blue is
//! just under 1.0 is such a NaN: in the session of 1 Dec, black blobs and holes ringed in black
//! along the brightness contours of a storm's clouds (frames 46584, 46643, 46752).
//!
//! Ported from Saul5662 (GPL-3.0, as this tree), behind a switch here.

use super::{Fields, Inst, Lower, Operand, Reg, Value};

#[cfg(test)]
thread_local! {
    /// A test's choice for [`packed_word_store`], for its thread only.
    pub(in crate::emit) static TEST_PACKED_WORD_STORE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether an image store of one packed word to all four channels stores the word as an
/// integer (the module notes). `VICTORY_PACKED_WORD_STORE=1` turns it on; off by default.
/// Read once: part of the translation, so the shader cache keys on it (`victory-gpu`'s does).
/// Counted in [`super::super::switch_counts`] as [`super::super::PACKED`].
pub(super) fn packed_word_store() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_PACKED_WORD_STORE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PACKED_WORD_STORE").is_some_and(|v| v == "1"))
}

/// The instructions that put a word together from bit fields: a word one of them made is
/// integer data, never a float a float operation gave.
const ASSEMBLY: [&str; 7] = [
    "v_or_b32",
    "v_or3_b32",
    "v_lshl_or_b32",
    "v_and_or_b32",
    "v_bfi_b32",
    "v_perm_b32",
    "v_alignbit_b32",
];

/// How many plain copies are followed back to the value first made.
const COPIES: usize = 8;

impl<'a> Lower<'a> {
    /// The value the image store `inst` writes to all four channels from VGPRs
    /// `reg..reg + 4`, if it is one word an [`ASSEMBLY`] instruction made (through plain
    /// `v_mov_b32` copies): see the module notes.
    pub(super) fn packed_word(&self, inst: &Inst, reg: u8) -> Option<Value> {
        let writer = |v: Value| {
            self.x
                .p
                .blocks
                .iter()
                .flat_map(|b| &b.insts)
                .find(|i| i.writes.iter().any(|w| w.1 == v))
        };
        // Through copies (no modifier, no other lane's value) to the value first made.
        let source = |mut v: Value| {
            for _ in 0..COPIES {
                let Some(w) = writer(v) else { return v };
                let Fields::Valu(f) = &w.fields else { return v };
                let plain = f.neg == 0
                    && f.abs == 0
                    && !f.clamp
                    && f.omod == 0
                    && f.sdwa.is_none()
                    && f.dpp.is_none();
                match (w.name(), f.src.first()) {
                    ("v_mov_b32", Some(&Operand::Vector { reg: copied, .. })) if plain => {
                        match w.read(Reg::V(copied)) {
                            Some(from) => v = from,
                            None => return v,
                        }
                    }
                    _ => return v,
                }
            }
            v
        };
        let first = source(inst.read(Reg::V(reg))?);
        for k in 1..4u8 {
            if source(inst.read(Reg::V(reg.checked_add(k)?))?) != first {
                return None;
            }
        }
        ASSEMBLY.contains(&writer(first)?.name()).then_some(first)
    }
}
