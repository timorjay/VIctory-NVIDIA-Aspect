//! Atomic additions on group-shared memory of a negated value written as
//! compare-exchange loops (`VICTORY_LDS_ATOMIC_SUB_LOOP`,
//! [`crate::emit::lds_atomic_sub_loop`]).
//!
//! NVIDIA's compiler refuses a compute pipeline whose program does an atomic
//! subtraction on group-shared memory as out of memory (`E_OUTOFMEMORY`,
//! 0x8007000E), whatever the rest of the program, and it takes an atomic
//! addition of a negated value for the subtraction it is. `ds_sub_u32` is a
//! loop already (`Lower::lds_sub`); this is for `ds_add_u32` of a value the
//! console code negated itself (`v_sub_nc_u32 v, 0, v` before it):
//! weatherParticle `CS_BeginUpdate` (compute `7f61193d2c0e5f22`), whose
//! translation reads `atomicrmw add (@lds[0]), (sub 0, x)`, was refused that
//! way all through the player's session of 1 Dec on an RTX 5070.
//!
//! In DXIL an `atomicrmw` is always on group-shared memory (atomics on views
//! are `dx.op` calls), so every one the module has is looked at. Port of
//! readmet3xt-lab/foxhound 10d0d7c (`Module::atomic_subtracts`; itself
//! trustno1-coder/VIctory-NVIDIA #1939 and Marvisak/VIctory #3619 by
//! notquiteog; GPL-3.0 as this tree), behind a switch instead of a check of
//! the adapter's vendor.

use super::{Bin, Module, Op, Rmw, Term, V, pred};

impl Module {
    /// Whether `v` is written as the negation of a value: `0 - x`, `x * -1`
    /// or `(x ^ -1) + 1`.
    pub(super) fn is_negation(&self, v: V) -> bool {
        let V::Inst(i) = v else { return false };
        let is = |v: V, k: i64| self.int_value(v) == Some(k);
        match self.insts[i as usize].op {
            Op::Bin(Bin::Sub, a, _) => is(a, 0),
            Op::Bin(Bin::Mul, a, b) => is(a, -1) || is(b, -1),
            Op::Bin(Bin::Add, a, b) => [(a, b), (b, a)].into_iter().any(|(n, one)| {
                is(one, 1)
                    && matches!(n, V::Inst(j) if matches!(
                        self.insts[j as usize].op,
                        Op::Bin(Bin::Xor, p, q) if is(p, -1) || is(q, -1)
                    ))
            }),
            _ => false,
        }
    }

    /// Every atomic addition of a value written as a negation
    /// ([`Module::is_negation`]) becomes a compare-exchange loop with the same
    /// result: the dword is read, then exchanged for itself plus the value
    /// until no other thread wrote it in between, and the value it held then
    /// is the old value the atomic returned. Each round at least one of the
    /// threads that contend for the dword gets its exchange, so the loop ends.
    /// Returns how many were rewritten.
    ///
    /// The addition stays an addition of the same operand (wrapping as the
    /// atomic does); only its form changes. The compiler makes pipelines of
    /// an addition of anything else (`x`, `5 - x`, a negative constant), so
    /// those are left as they are.
    ///
    /// The block of such an atomic ends before it and goes to the loop; what
    /// followed it is a new block, which phis now name where they named the
    /// old one (the old block's way out is the new one's).
    pub(crate) fn atomic_subtracts(&mut self) -> usize {
        let mut done = 0;
        let mut b = 0;
        while b < self.blocks.len() {
            let found = self.blocks[b]
                .body
                .iter()
                .position(|&i| match self.insts[i as usize].op {
                    Op::AtomicRmw(Rmw::Add, _, v) => self.is_negation(v),
                    _ => false,
                });
            let Some(at) = found else {
                b += 1;
                continue;
            };
            let i = self.blocks[b].body[at];
            let Op::AtomicRmw(_, p, v) = self.insts[i as usize].op else {
                unreachable!("the atomic found above")
            };
            let ty = self.insts[i as usize].ty;
            let (lp, tail) = (self.new_block(), self.new_block());
            // What followed the atomic, and the block's way out.
            let rest = self.blocks[b].body.split_off(at + 1);
            self.blocks[b].body.pop();
            self.blocks[tail].body = rest;
            self.blocks[tail].term = self.blocks[b].term.take();
            for inst in &mut self.insts {
                if let Op::Phi(incoming) = &mut inst.op {
                    for (_, from) in incoming {
                        if *from == b {
                            *from = tail;
                        }
                    }
                }
            }
            let init = self.load(b, p);
            self.terminate(b, Term::Br(lp));
            // The atomic's own slot is the loop's phi, the old value: what
            // read the atomic's result reads it.
            self.blocks[lp].phis.push(i);
            let old = V::Inst(i);
            let new = self.push(lp, ty, Op::Bin(Bin::Add, old, v));
            let prev = self.cmpxchg(lp, p, old, new);
            let same = self.cmp(lp, pred::EQ, prev, old);
            self.insts[i as usize].op = Op::Phi(vec![(init, b), (prev, lp)]);
            self.terminate(lp, Term::CondBr(same, tail, lp));
            done += 1;
            // (The rest of the block is looked at as `tail`, a later block.)
            b += 1;
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::super::Attr;
    use super::*;

    /// Entry: four atomics on one LDS dword (an addition of a negation, of
    /// the value itself, of a negation again, of `5 - x`), then a branch to
    /// `join`, whose phi names the entry and reads the first atomic.
    #[test]
    fn atomic_additions_of_a_negation_become_loops() {
        let build = || {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(i32t, vec![i32t]);
            let f = m.function("dx.op.synthetic", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let arr = m.array(4, i32t);
            let lds = m.global("lds", arr, 3);
            let (entry, join) = (m.new_block(), m.new_block());
            let (zero, one) = (m.i32(0), m.i32(1));
            let x = m.call(entry, f, vec![one]);
            let p = m.element(entry, lds, zero);
            let neg = m.bin(entry, Bin::Sub, zero, x);
            let a = m.atomic(entry, Rmw::Add, p, neg);
            let b = m.atomic(entry, Rmw::Add, p, x);
            let c = m.atomic(entry, Rmw::Add, p, neg);
            let five = m.i32(5);
            let rest = m.bin(entry, Bin::Sub, five, x);
            let d = m.atomic(entry, Rmw::Add, p, rest);
            m.terminate(entry, Term::Br(join));
            let phi = m.phi(join, i32t);
            m.set_phi(phi, vec![(a, entry)]);
            for v in [phi, b, c, d] {
                m.call(join, f, vec![v]);
            }
            m.terminate(join, Term::Ret);
            (m, entry, join, [a, b, c, d], phi, (neg, x, p))
        };
        let (mut m, entry, join, [a, b, c, d], phi, (neg, _, p)) = build();
        let plain = m.write();
        assert_eq!(m.atomic_subtracts(), 2);
        let op = |m: &Module, v: V| match v {
            V::Inst(i) => m.insts[i as usize].op.clone(),
            _ => unreachable!(),
        };
        // The two additions of a negation are the old values of their loops;
        // the others stay atomics.
        assert!(matches!(op(&m, a), Op::Phi(_)) && matches!(op(&m, c), Op::Phi(_)));
        assert!(matches!(op(&m, b), Op::AtomicRmw(Rmw::Add, ..)));
        assert!(matches!(op(&m, d), Op::AtomicRmw(Rmw::Add, ..)));
        assert_eq!(m.blocks.len(), 6);
        // Each loop starts from a read of the dword, adds the same operand to
        // its old value, exchanges on the same dword, goes round on itself
        // while another thread wrote it in between and leaves to what
        // followed the atomic; its phi is the old value.
        let mut at = entry;
        for old in [a, c] {
            let Some(Term::Br(lp)) = m.blocks[at].term else {
                panic!("no loop")
            };
            let Some(Term::CondBr(same, tail, again)) = m.blocks[lp].term else {
                panic!("no exit")
            };
            assert_eq!(again, lp);
            let V::Inst(o) = old else { unreachable!() };
            assert_eq!(m.blocks[lp].phis, vec![o]);
            let Op::Phi(incoming) = op(&m, old) else {
                panic!()
            };
            let &[(init, from_head), (prev, from_loop)] = &incoming[..] else {
                panic!("{incoming:?}")
            };
            assert_eq!((from_head, from_loop), (at, lp));
            assert!(matches!(op(&m, init), Op::Load(q) if q == p));
            let body: Vec<Op> = m.blocks[lp]
                .body
                .iter()
                .map(|&i| m.insts[i as usize].op.clone())
                .collect();
            assert!(matches!(body[0], Op::Bin(Bin::Add, o2, n) if o2 == old && n == neg));
            assert!(matches!(body[1], Op::CmpXchg(q, e, _) if q == p && e == old));
            assert!(matches!(op(&m, prev), Op::Extract(..)));
            assert!(matches!(op(&m, same), Op::Cmp(pred::EQ, l, r) if l == prev && r == old));
            at = tail;
        }
        // The last tail keeps the entry's way out, and the join's phi names it.
        assert!(matches!(m.blocks[at].term, Some(Term::Br(j)) if j == join));
        let Op::Phi(incoming) = op(&m, phi) else {
            panic!()
        };
        assert_eq!(incoming, vec![(a, at)]);
        assert_ne!(m.write(), plain);
        // Nothing is left to do.
        assert_eq!(m.atomic_subtracts(), 0);
        // The other spellings of a negation.
        let (mut m, entry, _, _, _, (neg, x, _)) = build();
        let V::Inst(n) = neg else { unreachable!() };
        assert!(m.is_negation(neg) && !m.is_negation(x));
        let (ones, one) = (m.i32(u32::MAX), m.i32(1));
        m.insts[n as usize].op = Op::Bin(Bin::Mul, x, ones);
        assert!(m.is_negation(neg));
        let not = m.bin(entry, Bin::Xor, ones, x);
        m.insts[n as usize].op = Op::Bin(Bin::Add, one, not);
        assert!(m.is_negation(neg));
        m.insts[n as usize].op = Op::Bin(Bin::Add, x, not);
        assert!(!m.is_negation(neg));
        // A negative constant is not one (the compiler takes it).
        let minus_one = m.i32(u32::MAX);
        assert!(!m.is_negation(minus_one));
    }
}
