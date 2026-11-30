//! Constant buffers a program reads through the view heap, read as raw bytes
//! (`VICTORY_CBV_IN_PLACE`, [`super::super::shader::cbv_in_place`]; off by
//! default). The host then shows a table's constant buffer views in place, as
//! raw buffer views of its copy of the title's memory: those need their offset
//! on 16 bytes, a constant buffer view needs 256, and the console places them
//! on 16 (docs/bindless-cbv.md).
//!
//! Every read the program would make through a constant buffer handle from the
//! heap (a table's view, or one it picks from the heap) is made through a raw
//! handle instead: the slot holds a raw view whatever reads it. Root constant
//! views (`Source::Built`, bound by register) and the user data stay constant
//! buffers.

use super::{Attr, Bin, Lower, Site, Source, V, Why};

impl<'a> Lower<'a> {
    /// The handle to read the constant buffer `src` (loaded at `site`)
    /// through, and whether it is a raw view's ([`raw_constants`]).
    pub(super) fn constants_handle(&mut self, site: Site, src: &Source) -> Result<(V, bool), Why> {
        let raw = raw_constants(src);
        let props = if raw { (11, 0) } else { (13, 0x1_0000) };
        Ok((self.handle(site, src, false, props)?, raw))
    }

    /// The dword at byte `a` of the constant buffer `h`, read through a raw
    /// view if `raw` ([`Self::constants_handle`]).
    pub(super) fn constant_dword(&mut self, h: V, raw: bool, a: V) -> V {
        if !raw {
            return self.cbuffer_dword(h, a);
        }
        let at = self.dword_of(a);
        self.raw_dword(h, at)
    }

    /// `count` dwords from byte `a` on of the raw view `h` of constants, as
    /// one console load reads them: one call for every four with wide loads
    /// (`Self::wide_loads`), else one each.
    pub(super) fn raw_constants_at(&mut self, h: V, a: V, count: u32) -> Vec<V> {
        let at = self.dword_of(a);
        if Self::wide_loads() {
            return self.raw_dwords(h, at, count);
        }
        let c = self.cur;
        (0..count)
            .map(|k| {
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, at, off);
                self.raw_dword(h, a)
            })
            .collect()
    }

    /// The dword at byte `a` (on 4 bytes) of raw view `h`, as an integer.
    fn raw_dword(&mut self, h: V, a: V) -> V {
        let c = self.cur;
        let (u, align, mask) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4), self.s.m.i8(1));
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, a, u, mask, align],
        );
        let x = self.s.m.extract(c, r, 0);
        self.as_int(x)
    }

    /// Byte `a` on the dword that holds it: the console's scalar loads read
    /// whole dwords (the low two bits of the offset are dropped), and so does
    /// [`Self::cbuffer_dword`]'s row and column.
    fn dword_of(&mut self, a: V) -> V {
        let c = self.cur;
        let mask = self.s.m.i32(!3);
        self.s.m.bin(c, Bin::And, a, mask)
    }
}

/// Whether a constant buffer read through `src` is read as raw bytes: with
/// [`super::super::shader::cbv_in_place`], every descriptor the program takes
/// from the view heap (loaded from a table or from the heap itself, or chosen
/// among such), whose slot the host makes a raw view of. A descriptor built in
/// the code around a root address, or fixed in the code, is no slot's.
fn raw_constants(src: &Source) -> bool {
    super::super::shader::cbv_in_place() && from_heap(src)
}

/// Whether every descriptor `src` may be is one read from the view heap.
fn from_heap(src: &Source) -> bool {
    src.leaves()
        .iter()
        .all(|leaf| matches!(leaf, Source::Loaded { .. } | Source::Fetched { .. }))
}

#[cfg(test)]
mod tests {
    use super::{Source, from_heap};
    use crate::resource::{Address, CODE};

    #[test]
    fn heap_descriptors_are_loaded_or_fetched_ones_and_their_choices() {
        let loaded = || Source::Loaded { load: (0, 1), first: 0 };
        let fetched = || Source::Fetched { load: (0, 2), first: 4 };
        let built = || Source::Built {
            address: Address { param: CODE, offset: 0, dynamic: None },
            bits: 0,
            words: [0, 0],
        };
        assert!(from_heap(&loaded()));
        assert!(from_heap(&fetched()));
        assert!(from_heap(&Source::Phi { block: 1, args: vec![loaded(), fetched()] }));
        assert!(from_heap(&Source::LanePhi { block: 1, args: vec![Some(loaded()), None] }));
        // A root view by address, and a descriptor fixed in the code.
        assert!(!from_heap(&built()));
        assert!(!from_heap(&Source::Constant(vec![0; 4])));
        assert!(!from_heap(&Source::Phi { block: 1, args: vec![loaded(), built()] }));
    }
}
