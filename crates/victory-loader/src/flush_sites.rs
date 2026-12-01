//! A census of the cache-line write-backs in the title's code, logged once at load in
//! diagnostics builds (plan item M2, docs/PERF-SWEEP-PLAN.md section 8).
//!
//! On the console the GPU reads cached non-coherent memory (protection `0x2004`) without looking
//! into the CPU's caches: what the title's CPU writes there reaches the GPU once the title writes
//! the lines back. If the title wrote back everything it writes there before the GPU reads it, its
//! write-backs would tell the runtime what changed, and the guards (write faults on read-only
//! blocks, `victory-gpu`'s `watch`) could leave that memory, as Cemu learns the guest's writes
//! from its cache flushes (`LatteBufferCache_notifyDCFlush`).
//!
//! The runtime sees none of these write-backs today. `clwb` runs as it is on a processor that has
//! it (AMD from Zen 2, which the title is built for, so the Ryzen this is measured on; Intel from
//! Ice Lake). On one that lacks it the first `clwb` at each place faults and is replaced by no-ops
//! (`console_insn.rs`), or the fault is stepped over, a whole write-back loop at once
//! (`crash.rs`, [`crate::crash::clwb_loop`]). `clflush` and `clflushopt` run on every x86-64
//! processor of the last decade. No system call of the runtime's (`victory-hle`) writes back or
//! flushes a range of the title's memory. To see them, each place would have to become a jump to
//! code of ours that notes the line and writes it back, as `write_sites.rs` does for flag writes.
//!
//! This counts the places first: `clwb`, `clflushopt` and `clflush` with a memory operand in the
//! image's executable sections, how many of the `clwb` places begin the one-line-a-pass loop
//! `crash.rs` knows (a whole buffer written back), and the first image offsets of each. Nothing of
//! the title's code is kept or changed.
//!
//! The scan reads bytes, not instructions: bytes inside another instruction, or data in a code
//! section, can look like one of these. `clwb` and `clflushopt` need three fixed bytes and a ModRM
//! byte to match, so chance matches are rare; `clflush` has no prefix to match, so its count is an
//! upper bound.

/// What a write-back instruction is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `clwb m8` (`66 [rex] 0f ae /6`): the line written back, kept in the cache.
    Clwb,
    /// `clflushopt m8` (`66 [rex] 0f ae /7`): written back and dropped from the cache.
    Clflushopt,
    /// `clflush m8` (`[rex] 0f ae /7`): the same, ordered with other stores.
    Clflush,
}

/// The image offsets kept of each kind (the first found).
pub const KEPT: usize = 32;

/// What the scan found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Census {
    pub clwb: usize,
    /// Of the `clwb` places, those that begin a one-line-a-pass loop ([`crate::crash::clwb_loop`]).
    pub clwb_loops: usize,
    pub clflushopt: usize,
    pub clflush: usize,
    /// The first [`KEPT`] image offsets of each kind: `clwb`, `clflushopt`, `clflush`.
    pub places: [Vec<usize>; 3],
}

impl Census {
    fn note(&mut self, kind: Kind, looped: bool, offset: usize) {
        let k = match kind {
            Kind::Clwb => {
                self.clwb += 1;
                self.clwb_loops += usize::from(looped);
                0
            }
            Kind::Clflushopt => {
                self.clflushopt += 1;
                1
            }
            Kind::Clflush => {
                self.clflush += 1;
                2
            }
        };
        if self.places[k].len() < KEPT {
            self.places[k].push(offset);
        }
    }
}

/// The bytes of a memory operand whose ModRM byte begins `code` (ModRM, SIB, displacement);
/// `None` for a register operand or truncated bytes.
fn memory_operand(code: &[u8]) -> Option<usize> {
    let modrm = *code.first()?;
    let (mode, rm) = (modrm >> 6, modrm & 7);
    if mode == 3 {
        return None;
    }
    let mut len = 1;
    let mut base = rm;
    if rm == 4 {
        base = *code.get(1)? & 7;
        len += 1;
    }
    len += match mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    (len <= code.len()).then_some(len)
}

/// The write-back instruction at the start of `code`, prefixes included, and its length.
pub fn write_back(code: &[u8]) -> Option<(Kind, usize)> {
    let p66 = *code.first()? == 0x66;
    let mut at = usize::from(p66);
    if code.get(at).is_some_and(|b| b & 0xf0 == 0x40) {
        at += 1;
    }
    if code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let kind = match ((modrm >> 3) & 7, p66) {
        (6, true) => Kind::Clwb,
        (7, true) => Kind::Clflushopt,
        (7, false) => Kind::Clflush,
        // xsaveopt, the fences, the other 0f ae instructions.
        _ => return None,
    };
    let operand = memory_operand(&code[at + 2..])?;
    Some((kind, at + 2 + operand))
}

/// Adds the write-backs in `code`, which lies at image offset `offset`, to `into`.
pub fn census(code: &[u8], offset: usize, into: &mut Census) {
    let mut i = 0;
    while i < code.len() {
        // Every form begins with 66, a REX prefix or 0f.
        let b = code[i];
        if b != 0x66 && b != 0x0f && b & 0xf0 != 0x40 {
            i += 1;
            continue;
        }
        match write_back(&code[i..]) {
            Some((kind, len)) => {
                let looped = kind == Kind::Clwb && crate::crash::clwb_loop(&code[i..]).is_some();
                into.note(kind, looped, offset + i);
                i += len;
            }
            None => i += 1,
        }
    }
}

/// Whether this processor has `clwb` (CPUID leaf 7, EBX bit 24).
#[cfg(target_arch = "x86_64")]
fn has_clwb() -> bool {
    // SAFETY: every x86-64 processor has CPUID; leaf 7 is asked only where leaf 0 says it is
    // there. (`allow`: the intrinsics are safe functions in newer compilers.)
    #[allow(unused_unsafe)]
    let most = unsafe { std::arch::x86_64::__cpuid(0) }.eax;
    if most < 7 {
        return false;
    }
    // SAFETY: as above.
    #[allow(unused_unsafe)]
    let leaf = unsafe { std::arch::x86_64::__cpuid_count(7, 0) };
    leaf.ebx & (1 << 24) != 0
}

#[cfg(not(target_arch = "x86_64"))]
fn has_clwb() -> bool {
    false
}

/// Counts the write-backs in the executable sections of the image `name`, mapped at `base` with
/// `size` bytes, and says what it found in the log.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped, with its sections readable.
pub unsafe fn log_census(name: &str, base: usize, size: usize, sections: &[victory_pe::SectionInfo]) {
    const EXECUTE: u32 = 0x2000_0000;
    let started = std::time::Instant::now();
    let mut found = Census::default();
    let mut bytes = 0;
    for s in sections.iter().filter(|s| s.characteristics & EXECUTE != 0) {
        let from = s.rva as usize;
        let Some(end) = from.checked_add(s.virtual_size as usize).filter(|&end| end <= size) else {
            continue;
        };
        // SAFETY: an executable section inside the mapped image (checked above), readable.
        let code = unsafe { std::slice::from_raw_parts((base + from) as *const u8, end - from) };
        census(code, from, &mut found);
        bytes += end - from;
    }
    let list = |places: &[usize]| places.iter().map(|o| format!("{o:#x}")).collect::<Vec<_>>().join(" ");
    tracing::info!(
        image = name,
        "cache-line write-backs in the title's code (plan item M2): {} clwb, {} of them one-line-a-pass loops; {} \
         clflushopt; {} clflush (an upper bound); in {} MB of code, {:.0} ms. This processor {}. First places \
         (image offsets): clwb {}; clflushopt {}; clflush {}",
        found.clwb,
        found.clwb_loops,
        found.clflushopt,
        found.clflush,
        bytes >> 20,
        started.elapsed().as_secs_f64() * 1e3,
        if has_clwb() {
            "runs clwb itself: the runtime sees none of them"
        } else {
            "lacks clwb: each place faults once and is made no-ops (console_insn.rs), unseen after"
        },
        list(&found.places[0]),
        list(&found.places[1]),
        list(&found.places[2]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_backs_and_their_lengths() {
        // clwb [rax]; [r8]; [rcx+0x40]; [rsp+8]; [rip+disp32]
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0x30]), Some((Kind::Clwb, 4)));
        assert_eq!(write_back(&[0x66, 0x41, 0x0f, 0xae, 0x30]), Some((Kind::Clwb, 5)));
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0x71, 0x40]), Some((Kind::Clwb, 5)));
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0x74, 0x24, 0x08]), Some((Kind::Clwb, 6)));
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0x35, 1, 2, 3, 4]), Some((Kind::Clwb, 8)));
        // clflushopt [rax]; clflush [rax]; clflush [r9+0x10]; clflush [rax+rcx*8+disp32]
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0x38]), Some((Kind::Clflushopt, 4)));
        assert_eq!(write_back(&[0x0f, 0xae, 0x38]), Some((Kind::Clflush, 3)));
        assert_eq!(write_back(&[0x41, 0x0f, 0xae, 0x79, 0x10]), Some((Kind::Clflush, 5)));
        assert_eq!(write_back(&[0x0f, 0xae, 0xbc, 0xc8, 1, 2, 3, 4]), Some((Kind::Clflush, 8)));
        // Not write-backs: sfence, xsaveopt [rax], tpause eax, ldmxcsr [rax], a plain mov,
        // truncated bytes.
        assert_eq!(write_back(&[0x0f, 0xae, 0xf8]), None);
        assert_eq!(write_back(&[0x0f, 0xae, 0x30]), None);
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0xf0]), None);
        assert_eq!(write_back(&[0x0f, 0xae, 0x10]), None);
        assert_eq!(write_back(&[0x48, 0x89, 0x08]), None);
        assert_eq!(write_back(&[0x66, 0x0f, 0xae, 0x74, 0x24]), None);
        assert_eq!(write_back(&[0x66, 0x0f, 0xae]), None);
        assert_eq!(write_back(&[]), None);
    }

    #[test]
    fn a_census_of_code() {
        let mut code = vec![0x90u8; 8];
        // At 8: clwb [rcx]; add rcx, 0x40; cmp rcx, rax; jbe top (a loop of 13 bytes).
        code.extend([0x66, 0x0f, 0xae, 0x31, 0x48, 0x83, 0xc1, 0x40, 0x48, 0x39, 0xc1, 0x76, 0xf3]);
        // At 21: clwb [rax] alone; at 25: clflushopt [rax]; at 29: sfence; at 32: clflush [rax].
        code.extend([0x66, 0x0f, 0xae, 0x30]);
        code.extend([0x66, 0x0f, 0xae, 0x38]);
        code.extend([0x0f, 0xae, 0xf8]);
        code.extend([0x0f, 0xae, 0x38]);
        // At 35: a clwb cut short by the end of the section.
        code.extend([0x66, 0x0f, 0xae, 0x74]);
        let mut found = Census::default();
        census(&code, 0x1000, &mut found);
        assert_eq!((found.clwb, found.clwb_loops, found.clflushopt, found.clflush), (2, 1, 1, 1));
        assert_eq!(found.places, [vec![0x1008, 0x1015], vec![0x1019], vec![0x1020]]);
        // A second section adds to the same census.
        census(&[0x66, 0x0f, 0xae, 0x30], 0x9000, &mut found);
        assert_eq!(found.clwb, 3);
        assert_eq!(found.places[0], vec![0x1008, 0x1015, 0x9000]);
    }

    #[test]
    fn only_the_first_places_are_kept() {
        let code: Vec<u8> = (0..KEPT + 5).flat_map(|_| [0x0f, 0xae, 0x38]).collect();
        let mut found = Census::default();
        census(&code, 0, &mut found);
        assert_eq!(found.clflush, KEPT + 5);
        assert_eq!(found.places[2].len(), KEPT);
        assert_eq!(found.places[2][KEPT - 1], (KEPT - 1) * 3);
    }
}
