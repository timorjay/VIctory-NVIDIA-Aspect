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
//!
//! **The loops recorded** (`VICTORY_FLUSH_SITES=1`, read once at load; off, nothing is changed).
//! Each one-line-a-pass `clwb` loop ([`crate::crash::clwb_loop`]) becomes a jump to a stub of ours
//! ([`loop_stub`]) that runs the same loop without its write-backs (the PC's caches are coherent
//! with everything that reads the title's memory here, so a write-back does nothing a PC needs),
//! records the range in a ring of ours (the base register at entry and as the loop leaves it,
//! and the place's number), and goes on after the loop with every register and the flags as the
//! loop leaves them. `victory-gpu` (`flushes`) reads the ring ([`drain`]): write-backs per frame
//! by memory class and by place, and with `VICTORY_FLUSH_VERIFY` a comparison with what the guards
//! find written. Nothing the title or the card sees changes; the guards stay as they are.
//!
//! The places are the loops the scan finds, whatever the title's build: what has not the loop's
//! exact shape is left alone, as is a loop a branch might enter where the jump's bytes lie
//! ([`lands_on`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Places changed into a jump to a stub, at most.
pub const SITES: usize = 64;

/// One record of the ring: the loop's base register at entry and as the loop left it, the place's
/// number (the order of [`apply`]'s list), and the record's number plus one, stored last.
#[repr(C)]
struct Slot {
    start: AtomicU64,
    end: AtomicU64,
    site: AtomicU64,
    seq: AtomicU64,
}

impl Slot {
    const fn new() -> Slot {
        Slot { start: AtomicU64::new(0), end: AtomicU64::new(0), site: AtomicU64::new(0), seq: AtomicU64::new(0) }
    }
}

/// Records in the ring: a power of two.
const SLOTS: usize = 1 << 15;

/// Where the stubs record the loops they ran: a count of records taken (`head`, the first word),
/// then the slots (from 64 bytes in, 32 bytes each). Many threads write, one reads at a time
/// ([`drain`]).
///
/// A stub takes a number with `lock xadd` on `head` and writes its slot: `seq` 0, the range and the
/// place, then `seq` its number plus one. The reader takes a slot whose `seq` it finds to be the
/// number it wants plus one both before and after it reads the rest. A writer a whole ring ahead
/// clears `seq` before it changes anything else (stores are seen in order on x86-64, and loads are
/// done in order), so a record read while it is overwritten is seen torn and counted lost.
#[repr(C, align(64))]
struct Ring {
    head: AtomicU64,
    _room: [u64; 7],
    slots: [Slot; SLOTS],
}

const _: () = assert!(std::mem::offset_of!(Ring, slots) == 64 && std::mem::size_of::<Slot>() == 32);
const _: () = assert!(SLOTS.is_power_of_two() && SLOTS <= 1 << 31);

impl Ring {
    const fn new() -> Ring {
        Ring { head: AtomicU64::new(0), _room: [0; 7], slots: [const { Slot::new() }; SLOTS] }
    }

    /// What a stub does, in Rust: for tests.
    #[cfg(test)]
    fn push(&self, start: u64, end: u64, site: u64) {
        let n = self.head.fetch_add(1, Ordering::AcqRel);
        let slot = &self.slots[n as usize & (SLOTS - 1)];
        slot.seq.store(0, Ordering::Release);
        slot.start.store(start, Ordering::Release);
        slot.end.store(end, Ordering::Release);
        slot.site.store(site, Ordering::Release);
        slot.seq.store(n + 1, Ordering::Release);
    }

    /// Hands `each` the records from `tail` on (start, end, place), in order, and moves `tail` past
    /// them; stops at one still being written. How many were lost: overwritten before they were
    /// read, or while they were.
    fn drain(&self, tail: &mut u64, each: &mut dyn FnMut(u64, u64, u16)) -> u64 {
        let mut lost = 0;
        let head = self.head.load(Ordering::Acquire);
        if head.wrapping_sub(*tail) > SLOTS as u64 {
            lost += head - SLOTS as u64 - *tail;
            *tail = head - SLOTS as u64;
        }
        while *tail < head {
            let slot = &self.slots[*tail as usize & (SLOTS - 1)];
            let want = *tail + 1;
            let seq = slot.seq.load(Ordering::Acquire);
            if seq == want {
                let start = slot.start.load(Ordering::Acquire);
                let end = slot.end.load(Ordering::Acquire);
                let site = slot.site.load(Ordering::Acquire);
                if slot.seq.load(Ordering::Acquire) == want {
                    each(start, end, site as u16);
                } else {
                    lost += 1;
                }
            } else if seq < want && self.head.load(Ordering::Acquire) - *tail <= SLOTS as u64 {
                // Its writer has not finished it: the next look takes it.
                break;
            } else {
                // A writer a ring ahead has it, or is at it.
                lost += 1;
            }
            *tail += 1;
        }
        lost
    }
}

/// The ring the stubs of [`apply`] write.
static RING: Ring = Ring::new();
/// The next record [`drain`] reads.
static TAIL: Mutex<u64> = Mutex::new(0);

/// Hands `each` the write-back loops the title ran since the last call, in order: the base
/// register at entry and as the loop left it (`end - start` bytes written back a line a pass, from
/// the line of `start` on), and the place's number in [`apply_asked`]'s list. How many records
/// were lost (the ring went round before they were read).
pub fn drain(each: &mut dyn FnMut(u64, u64, u16)) -> u64 {
    let mut tail = TAIL.lock().unwrap_or_else(|e| e.into_inner());
    RING.drain(&mut tail, each)
}

/// The registers a stub keeps for itself (saved on the stack and put back): of `rax`, `rcx`,
/// `rdx` and `r8` to `r11`, the first three that are neither the loop's `base` nor its `limit`.
/// Their low three bits are never 4 or 5: none needs a SIB byte or names the instruction pointer.
fn scratch(base: u8, limit: u8) -> [u8; 3] {
    let mut free = [0u8, 1, 2, 8, 9, 10, 11].into_iter().filter(|&r| r != base && r != limit);
    [free.next().unwrap_or(0), free.next().unwrap_or(1), free.next().unwrap_or(2)]
}

/// A REX prefix: 64 bits wide (`w`), and the high bits of the ModRM register, the SIB index and
/// the base.
fn rex(w: bool, reg: u8, index: u8, base: u8) -> u8 {
    0x40 | u8::from(w) << 3 | (reg >> 3) << 2 | (index >> 3) << 1 | base >> 3
}

/// `push r64`.
fn push(out: &mut Vec<u8>, r: u8) {
    if r >= 8 {
        out.push(0x41);
    }
    out.push(0x50 | (r & 7));
}

/// `pop r64`.
fn pop(out: &mut Vec<u8>, r: u8) {
    if r >= 8 {
        out.push(0x41);
    }
    out.push(0x58 | (r & 7));
}

/// `mov [mem + disp8], r` (64 bits), `mem` one of [`scratch`]'s.
fn store(out: &mut Vec<u8>, mem: u8, disp: u8, r: u8) {
    out.extend([rex(true, r, 0, mem), 0x89, 0x40 | (r & 7) << 3 | (mem & 7), disp]);
}

/// `mov qword [mem + disp8], imm32` (sign-extended), `mem` one of [`scratch`]'s.
fn store_constant(out: &mut Vec<u8>, mem: u8, disp: u8, value: i32) {
    out.extend([rex(true, 0, 0, mem), 0xc7, 0x40 | (mem & 7), disp]);
    out.extend(value.to_le_bytes());
}

/// `jmp rel32` at `at` to `to`, if it reaches.
fn jump(at: usize, to: usize) -> Option<[u8; 5]> {
    let [a, b, c, d] = crate::title_patch::rel(at.checked_add(5)?, to)?;
    Some([0xe9, a, b, c, d])
}

/// The code at `stub` for the write-back loop at `at` (`code` from there, in the shape
/// [`crate::crash::clwb_loop`] knows), recording into the ring at `ring` as place `site`; and the
/// loop's length. `None` for another shape, or for a loop that compares with the stack pointer
/// (the stub's pushes move it).
///
/// ```text
///         push s1
///         mov  s1, base             ; where the range begins
/// again:  add  base, 0x40           ; the title's own two instructions,
///         cmp  base, limit          ; as they are
///         jbe  again
///         pushfq                    ; the flags the loop leaves
///         push s2
///         push s3
///         mov  s3, ring
///         mov  s2d, 1
///         lock xadd [s3], s2        ; s2: the record's number
///         push s2
///         and  s2d, SLOTS - 1
///         shl  s2, 5
///         lea  s3, [s3 + s2 + 64]   ; its slot
///         pop  s2
///         add  s2, 1
///         mov  qword [s3 + 24], 0   ; seq: being written
///         mov  [s3], s1             ; start
///         mov  [s3 + 8], base       ; end
///         mov  qword [s3 + 16], site
///         mov  [s3 + 24], s2        ; seq: written
///         pop  s3
///         pop  s2
///         popfq
///         pop  s1
///         jmp  past the loop
/// ```
///
/// The loop is the title's without its `clwb`: `base` and the flags end as the title's loop
/// leaves them, wrapping included, whatever `base` and `limit` hold. The pushes go below the
/// title's stack pointer, as a call's would (Windows keeps nothing there).
pub fn loop_stub(code: &[u8], at: usize, stub: usize, ring: u64, site: u32) -> Option<(usize, Vec<u8>)> {
    let pass = crate::crash::clwb_loop(code)?;
    let (base, limit) = (pass.base, pass.limit);
    if limit == 4 {
        return None;
    }
    // `clwb`: 66 [40|41] 0f ae /6; then `add` and `cmp` as the title has them; then `jbe`.
    let clwb = if code[1] & 0xf0 == 0x40 { 5 } else { 4 };
    let body = code.get(clwb..pass.len - 2)?;
    let back = i8::try_from(body.len() + 2).ok()?;
    let [s1, s2, s3] = scratch(base, limit);
    let mut out = Vec::with_capacity(160);
    push(&mut out, s1);
    out.extend([rex(true, base, 0, s1), 0x89, 0xc0 | (base & 7) << 3 | (s1 & 7)]); // mov s1, base
    out.extend(body);
    out.extend([0x76, back.wrapping_neg() as u8]); // jbe again
    out.push(0x9c); // pushfq
    push(&mut out, s2);
    push(&mut out, s3);
    out.extend([rex(true, 0, 0, s3), 0xb8 | (s3 & 7)]); // mov s3, imm64
    out.extend(ring.to_le_bytes());
    if s2 >= 8 {
        out.push(0x41);
    }
    out.push(0xb8 | (s2 & 7)); // mov s2d, 1
    out.extend(1u32.to_le_bytes());
    out.extend([0xf0, rex(true, s2, 0, s3), 0x0f, 0xc1, (s2 & 7) << 3 | (s3 & 7)]); // lock xadd [s3], s2
    push(&mut out, s2);
    if s2 >= 8 {
        out.push(0x41);
    }
    out.extend([0x81, 0xe0 | (s2 & 7)]); // and s2d, SLOTS - 1
    out.extend((SLOTS as u32 - 1).to_le_bytes());
    out.extend([rex(true, 0, 0, s2), 0xc1, 0xe0 | (s2 & 7), 5]); // shl s2, 5
    // lea s3, [s3 + s2 + 64]
    out.extend([rex(true, s3, s2, s3), 0x8d, 0x44 | (s3 & 7) << 3, (s2 & 7) << 3 | (s3 & 7), 64]);
    pop(&mut out, s2);
    out.extend([rex(true, 0, 0, s2), 0x83, 0xc0 | (s2 & 7), 1]); // add s2, 1
    store_constant(&mut out, s3, 24, 0);
    store(&mut out, s3, 0, s1);
    store(&mut out, s3, 8, base);
    store_constant(&mut out, s3, 16, i32::try_from(site).ok()?);
    store(&mut out, s3, 24, s2);
    pop(&mut out, s3);
    pop(&mut out, s2);
    out.push(0x9d); // popfq
    pop(&mut out, s1);
    let from = stub.checked_add(out.len())?;
    out.extend(jump(from, at.checked_add(pass.len)?)?);
    Some((pass.len, out))
}

/// Whether a branch in `code` (which lies at image offset `window_at`) might land at image offset
/// `target`: any byte that would begin a `jcc`, `jmp`, `call`, `loop` or `jrcxz` naming it. It
/// reads bytes, not instructions, so it may say yes where nothing branches there (for `rel8`, about
/// one place in fifteen); never no where a branch in `code` does.
pub fn lands_on(code: &[u8], window_at: usize, target: usize) -> bool {
    let to = |end: usize, rel: i64| (window_at + end) as i64 + rel == target as i64;
    let rel32 = |at: usize| code.get(at..at + 4).map(|b| i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    (0..code.len()).any(|i| match (code[i], code.get(i + 1).copied()) {
        (0x70..=0x7f | 0xe0..=0xe3 | 0xeb, Some(rel)) => to(i + 2, i64::from(rel as i8)),
        (0xe8 | 0xe9, _) => rel32(i + 1).is_some_and(|rel| to(i + 5, rel)),
        (0x0f, Some(0x80..=0x8f)) => rel32(i + 2).is_some_and(|rel| to(i + 6, rel)),
        _ => false,
    })
}

/// How far around a place [`lands_on`] looks for branches into it (the loops lie in functions far
/// smaller).
const AROUND: usize = 64 << 10;

/// A place [`apply`] changes: its image offset, and the loop's registers (for the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site {
    pub offset: usize,
    pub base: u8,
    pub limit: u8,
}

/// The write-back loops in `code` (at image offset `from`) that can be changed. One whose `clwb`
/// is four bytes gives the jump's fifth byte to the `add` after it: it is left (and said so in
/// `left`) where a branch might land on that `add`. One that compares with the stack pointer is
/// left too.
pub fn loops(code: &[u8], from: usize, left: &mut Vec<(usize, &'static str)>) -> Vec<Site> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < code.len() {
        // `clwb` begins with 66.
        if code[i] != 0x66 {
            i += 1;
            continue;
        }
        let Some((kind, len)) = write_back(&code[i..]) else {
            i += 1;
            continue;
        };
        let pass = if kind == Kind::Clwb { crate::crash::clwb_loop(&code[i..]) } else { None };
        let Some(pass) = pass else {
            i += len;
            continue;
        };
        let window = i.saturating_sub(AROUND)..(i + AROUND).min(code.len());
        if pass.limit == 4 {
            left.push((from + i, "it compares with the stack pointer"));
        } else if len < 5 && lands_on(&code[window.clone()], from + window.start, from + i + len) {
            left.push((from + i, "a branch may land inside the jump's bytes"));
        } else {
            found.push(Site { offset: from + i, base: pass.base, limit: pass.limit });
        }
        i += pass.len;
    }
    found
}

/// Writes the stub for the loop at `at` (whose bytes are `code`) at `stub`, then the jump to it
/// over the loop's first instruction; the loop's length.
///
/// # Safety
/// `at` is the title's code, which no thread runs yet, mapped for the loop's length; `stub` is
/// executable memory of ours within a `jmp rel32` of `at`, which nothing runs yet, with room for
/// [`crate::title_patch::STUB_LEN`] bytes.
#[cfg(windows)]
unsafe fn patch(at: usize, code: &[u8], stub: usize, ring: u64, site: u32) -> Result<usize, &'static str> {
    let (len, body) = loop_stub(code, at, stub, ring, site).ok_or("not the loop's shape")?;
    let jump = jump(at, stub).ok_or("the stub is out of reach")?;
    // SAFETY: as the caller says.
    unsafe {
        crate::title_patch::put_stub(stub, &body)?;
        crate::title_patch::write_code(at, &jump)?;
    }
    Ok(len)
}

/// Changes the write-back loops in the executable sections of the image mapped at `base` (`size`
/// bytes) into jumps to stubs that record them ([`loop_stub`]): the places changed, in the order
/// their records number them, and those left, with why.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped, its sections readable, and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, sections: &[victory_pe::SectionInfo]) -> (Vec<Site>, Vec<(usize, &'static str)>) {
    const EXECUTE: u32 = 0x2000_0000;
    let mut left = Vec::new();
    let mut found = Vec::new();
    // All found first, then changed: what is looked at is the title's own bytes.
    for s in sections.iter().filter(|s| s.characteristics & EXECUTE != 0) {
        let from = s.rva as usize;
        let Some(end) = from.checked_add(s.virtual_size as usize).filter(|&end| end <= size) else {
            continue;
        };
        // SAFETY: an executable section inside the mapped image (checked above), readable.
        let code = unsafe { std::slice::from_raw_parts((base + from) as *const u8, end - from) };
        found.extend(loops(code, from, &mut left));
    }
    let ring = std::ptr::addr_of!(RING) as u64;
    let mut done = Vec::new();
    for site in found {
        if done.len() >= SITES {
            left.push((site.offset, "past the most places recorded"));
            continue;
        }
        let at = base + site.offset;
        let Some(stub) = crate::title_patch::stub_near(at) else {
            left.push((site.offset, "no room for code near it"));
            continue;
        };
        // SAFETY: a loop found in a mapped section above, whose bytes nothing changed since.
        let code = unsafe { std::slice::from_raw_parts(at as *const u8, (size - site.offset).min(16)) }.to_vec();
        // SAFETY: as the caller says; the stub is fresh from `stub_near`.
        match unsafe { patch(at, &code, stub, ring, done.len() as u32) } {
            Ok(_) => done.push(site),
            Err(why) => left.push((site.offset, why)),
        }
    }
    (done, left)
}

/// [`apply`] if `VICTORY_FLUSH_SITES` is `1` (read once, here), saying what it did: the image
/// offsets of the places changed, in the order their records number them; none when off.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
pub unsafe fn apply_asked(name: &str, base: usize, size: usize, sections: &[victory_pe::SectionInfo]) -> Vec<usize> {
    const NAMES: [&str; 16] =
        ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
    if std::env::var_os("VICTORY_FLUSH_SITES").is_none_or(|v| v != "1") {
        return Vec::new();
    }
    // SAFETY: by the caller.
    let (done, left) = unsafe { apply(base, size, sections) };
    let list = done
        .iter()
        .map(|s| format!("{:#x} ({} to {})", s.offset, NAMES[usize::from(s.base & 15)], NAMES[usize::from(s.limit & 15)]))
        .collect::<Vec<_>>()
        .join(", ");
    let not = left.iter().map(|(at, why)| format!("{at:#x}: {why}")).collect::<Vec<_>>().join("; ");
    println!("title patch    VICTORY_FLUSH_SITES: {} write-back loops recorded, {} left", done.len(), left.len());
    tracing::info!(
        image = name,
        "the title's cache-line write-back loops recorded (VICTORY_FLUSH_SITES, plan item M2): {} places, by number: {}; \
         left: {}",
        done.len(),
        if list.is_empty() { "none" } else { list.as_str() },
        if not.is_empty() { "none" } else { not.as_str() },
    );
    done.iter().map(|s| s.offset).collect()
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

    /// clwb [rcx]; add rcx, 0x40; cmp rcx, rax; jbe top
    const RCX_LOOP: [u8; 13] = [0x66, 0x0f, 0xae, 0x31, 0x48, 0x83, 0xc1, 0x40, 0x48, 0x39, 0xc1, 0x76, 0xf3];
    /// clwb [r9]; add r9, 0x40; cmp r9, rax; jbe top
    const R9_LOOP: [u8; 14] = [0x66, 0x41, 0x0f, 0xae, 0x31, 0x49, 0x83, 0xc1, 0x40, 0x49, 0x39, 0xc1, 0x76, 0xf2];
    /// clwb [rcx]; add rcx, 0x40; cmp rcx, rsp; jbe top
    const RSP_LOOP: [u8; 13] = [0x66, 0x0f, 0xae, 0x31, 0x48, 0x83, 0xc1, 0x40, 0x48, 0x39, 0xe1, 0x76, 0xf3];

    #[test]
    fn a_stub_as_encoded() {
        assert_eq!(scratch(1, 0), [2, 8, 9]);
        assert_eq!(scratch(9, 2), [0, 1, 8]);
        assert_eq!(scratch(3, 6), [0, 1, 2]);
        let mut code = RCX_LOOP.to_vec();
        code.extend([0xcc; 3]);
        let (len, stub) = loop_stub(&code, 0x1000, 0x2000, 0x1234_5678_9abc, 7).unwrap();
        assert_eq!(len, 13);
        let mut want = vec![
            0x52, // push rdx
            0x48, 0x89, 0xca, // mov rdx, rcx
            0x48, 0x83, 0xc1, 0x40, 0x48, 0x39, 0xc1, // the title's add and cmp
            0x76, 0xf7, // jbe to the add
            0x9c, // pushfq
            0x41, 0x50, 0x41, 0x51, // push r8 ; push r9
            0x49, 0xb9, // mov r9, ring
        ];
        want.extend(0x1234_5678_9abcu64.to_le_bytes());
        want.extend([
            0x41, 0xb8, 1, 0, 0, 0, // mov r8d, 1
            0xf0, 0x4d, 0x0f, 0xc1, 0x01, // lock xadd [r9], r8
            0x41, 0x50, // push r8
            0x41, 0x81, 0xe0, 0xff, 0x7f, 0, 0, // and r8d, 7fffh
            0x49, 0xc1, 0xe0, 5, // shl r8, 5
            0x4f, 0x8d, 0x4c, 0x01, 0x40, // lea r9, [r9 + r8 + 64]
            0x41, 0x58, // pop r8
            0x49, 0x83, 0xc0, 1, // add r8, 1
            0x49, 0xc7, 0x41, 0x18, 0, 0, 0, 0, // mov qword [r9 + 24], 0
            0x49, 0x89, 0x51, 0x00, // mov [r9], rdx
            0x49, 0x89, 0x49, 0x08, // mov [r9 + 8], rcx
            0x49, 0xc7, 0x41, 0x10, 7, 0, 0, 0, // mov qword [r9 + 16], 7
            0x4d, 0x89, 0x41, 0x18, // mov [r9 + 24], r8
            0x41, 0x59, 0x41, 0x58, // pop r9 ; pop r8
            0x9d, 0x5a, // popfq ; pop rdx
            0xe9, // jmp past the loop
        ]);
        let rel = (0x1000 + 13) - (0x2000 + want.len() as i64 + 4);
        want.extend(i32::try_from(rel).unwrap().to_le_bytes());
        assert_eq!(stub, want);
        assert!(stub.len() <= crate::title_patch::STUB_LEN);
        // A loop over r9 keeps its prefixes; one cut short, or comparing with rsp, gets none.
        let (len, stub) = loop_stub(&R9_LOOP, 0x1000, 0x2000, 0, 0).unwrap();
        assert_eq!(len, 14);
        // push rcx ; mov rcx, r9 ; the title's add and cmp ; jbe ; pushfq
        assert_eq!(stub[..14], [0x51, 0x4c, 0x89, 0xc9, 0x49, 0x83, 0xc1, 0x40, 0x49, 0x39, 0xc1, 0x76, 0xf7, 0x9c]);
        assert!(loop_stub(&RCX_LOOP[..12], 0x1000, 0x2000, 0, 0).is_none());
        assert!(crate::crash::clwb_loop(&RSP_LOOP).is_some());
        assert!(loop_stub(&RSP_LOOP, 0x1000, 0x2000, 0, 0).is_none());
        // Out of a jump's reach.
        assert!(loop_stub(&RCX_LOOP, 0x1000, 0x1_0000_1000, 0, 0).is_none());
    }

    #[test]
    fn branches_into_a_place_are_seen() {
        // A window at 0x1000; the place looked at is 0x1104.
        let at = |bytes: &[u8], from: usize| {
            let mut code = vec![0x90u8; 0x200];
            code[from..from + bytes.len()].copy_from_slice(bytes);
            code
        };
        let jne = at(&[0x75, 0x12], 0xf0);
        assert!(lands_on(&jne, 0x1000, 0x1104));
        assert!(!lands_on(&jne, 0x1000, 0x1105));
        assert!(lands_on(&at(&[0xe9, 0xef, 0, 0, 0], 0x10), 0x1000, 0x1104));
        let rel = (0x104i32 - 0x156).to_le_bytes();
        assert!(lands_on(&at(&[0x0f, 0x85, rel[0], rel[1], rel[2], rel[3]], 0x150), 0x1000, 0x1104));
        assert!(!lands_on(&[0x90; 0x200], 0x1000, 0x1104));
        // Cut short at the end: no branch.
        assert!(!lands_on(&[0x90, 0x0f, 0x85, 0], 0x1000, 0x1104));
    }

    #[test]
    fn loops_that_can_be_changed() {
        let mut code = vec![0x90u8; 8];
        // At 8, 21 and 35.
        code.extend(RCX_LOOP);
        code.extend(R9_LOOP);
        code.extend(RSP_LOOP);
        let mut left = Vec::new();
        let found = loops(&code, 0x1000, &mut left);
        assert_eq!(found, vec![Site { offset: 0x1008, base: 1, limit: 0 }, Site { offset: 0x1015, base: 9, limit: 0 }]);
        assert_eq!(left, vec![(0x1023, "it compares with the stack pointer")]);
        // A branch to the first loop's add (at 12), where the jump's fifth byte would lie: that
        // one is left. The second's clwb has five bytes: nothing of the loop after it is changed.
        code.extend([0x75, (12i8 - 50) as u8]);
        left.clear();
        let found = loops(&code, 0x1000, &mut left);
        assert_eq!(found, vec![Site { offset: 0x1015, base: 9, limit: 0 }]);
        assert_eq!(left[0], (0x1008, "a branch may land inside the jump's bytes"));
    }

    #[test]
    fn the_ring_hands_over_in_order_and_counts_what_it_lost() {
        static R: Ring = Ring::new();
        let mut tail = 0;
        let mut got = Vec::new();
        for k in 0..5 {
            R.push(k * 0x40, k * 0x40 + 0x80, k);
        }
        assert_eq!(R.drain(&mut tail, &mut |s, e, site| got.push((s, e, site))), 0);
        assert_eq!(got.len(), 5);
        assert_eq!(got[4], (0x100, 0x180, 4));
        assert_eq!(tail, 5);
        // A record still being written (its number taken), and one after it: neither is taken yet.
        let n = R.head.fetch_add(1, Ordering::AcqRel);
        R.push(1, 2, 3);
        got.clear();
        assert_eq!(R.drain(&mut tail, &mut |s, e, site| got.push((s, e, site))), 0);
        assert!(got.is_empty());
        assert_eq!(tail, 5);
        // Its writer done: both, in order.
        let slot = &R.slots[n as usize];
        slot.start.store(9, Ordering::Release);
        slot.end.store(10, Ordering::Release);
        slot.site.store(1, Ordering::Release);
        slot.seq.store(n + 1, Ordering::Release);
        assert_eq!(R.drain(&mut tail, &mut |s, e, site| got.push((s, e, site))), 0);
        assert_eq!(got, vec![(9, 10, 1), (1, 2, 3)]);
        assert_eq!(tail, 7);
        // The ring went round before it was read: the oldest are lost, the rest come in order.
        for k in 0..SLOTS as u64 + 10 {
            R.push(k, k + 64, 0);
        }
        got.clear();
        assert_eq!(R.drain(&mut tail, &mut |s, e, site| got.push((s, e, site))), 10);
        assert_eq!(got.len(), SLOTS);
        assert_eq!(got[0], (10, 74, 0));
        assert_eq!(got[SLOTS - 1].0, SLOTS as u64 + 9);
        // A record a writer a ring ahead has written over: lost, not taken.
        let mut tail = R.head.load(Ordering::Acquire) - 1;
        R.slots[tail as usize & (SLOTS - 1)].seq.store(tail + 1 + SLOTS as u64, Ordering::Release);
        assert_eq!(R.drain(&mut tail, &mut |_, _, _| panic!("a record written over")), 1);
        // The ring a whole lap ahead of the reader, its writers not done: lost, nothing taken.
        R.head.fetch_add(SLOTS as u64 + 1, Ordering::AcqRel);
        assert_eq!(R.drain(&mut tail, &mut |_, _, _| panic!("a record not written")), 1);
    }

    /// A loop in code of a test's, changed, run: registers and flags as the loop leaves them, and
    /// its range in the ring.
    #[cfg(windows)]
    #[test]
    fn a_recorded_loop_leaves_what_the_loop_leaves() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        static R: Ring = Ring::new();
        type F = unsafe extern "system" fn(u64, u64, *mut [u64; 5]);
        // mov rax, rdx ; mov rdx, 1111h ; mov r9, 2222h (two of the stub's registers)
        let mut code = vec![0x48, 0x89, 0xd0, 0x48, 0xc7, 0xc2, 0x11, 0x11, 0, 0, 0x49, 0xc7, 0xc1, 0x22, 0x22, 0, 0];
        let at = code.len();
        code.extend(RCX_LOOP);
        // pushfq ; pop r10 ; and the flags, rcx, rax, rdx and r9 to [r8] ; ret
        code.extend([0x9c, 0x41, 0x5a, 0x4d, 0x89, 0x10, 0x49, 0x89, 0x48, 0x08, 0x49, 0x89, 0x40, 0x10]);
        code.extend([0x49, 0x89, 0x50, 0x18, 0x4d, 0x89, 0x48, 0x20, 0xc3]);
        // The loop as a PC needs it: its write-back a 4-byte no-op.
        let mut plain = code.clone();
        plain[at..at + 4].copy_from_slice(&[0x0f, 0x1f, 0x40, 0x00]);
        // SAFETY: fresh memory for code, a copy of it changed before it runs, and a stub.
        unsafe {
            let place = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(place, 0);
            let (second, stub) = (place + 0x1000, place + 0x2000);
            std::ptr::copy_nonoverlapping(plain.as_ptr(), place as *mut u8, plain.len());
            std::ptr::copy_nonoverlapping(code.as_ptr(), second as *mut u8, code.len());
            let ring = std::ptr::addr_of!(R) as u64;
            assert_eq!(patch(second + at, &code[at..], stub, ring, 5), Ok(13));
            assert_eq!(std::ptr::read((second + at) as *const u8), 0xe9);
            let (plain, changed): (F, F) = (std::mem::transmute::<usize, F>(place), std::mem::transmute::<usize, F>(second));
            let mut tail = 0;
            for (start, limit) in [(0x1000u64, 0x1080u64), (0x10c0, 0x1080), (0x1000, 0x1000), (0x1010, 0x2000), (0x7fff_0000, 0x7fff_ffc0), (0, 0)] {
                let mut out = [[0u64; 5]; 2];
                plain(start, limit, &mut out[0]);
                changed(start, limit, &mut out[1]);
                // CF PF AF ZF SF DF OF.
                out[0][0] &= 0xcd5;
                out[1][0] &= 0xcd5;
                assert_eq!(out[0], out[1], "{start:#x} to {limit:#x}");
                assert_eq!((out[1][3], out[1][4]), (0x1111, 0x2222));
                let mut got = Vec::new();
                assert_eq!(R.drain(&mut tail, &mut |s, e, site| got.push((s, e, site))), 0);
                assert_eq!(got, vec![(start, out[0][1], 5)], "{start:#x} to {limit:#x}");
            }
        }
    }
}
