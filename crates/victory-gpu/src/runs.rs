//! Runs of changed bytes found 64 bytes at a time, as one mask of the bytes
//! that differ (`VICTORY_CHANGED_RUNS`, `crate::shadow`).
//!
//! The byte walk it stands beside ([`crate::shadow`]'s `changed_runs` and
//! `back_piece`) skips equal bytes many at a time but goes through every
//! differing run byte by byte. Here each 64 bytes give one `u64` whose bit
//! `k` says byte `k` differs (two AVX2 or four SSE2 compares and
//! movemasks), and runs are read off it with `trailing_zeros` and
//! `trailing_ones`; a run open at a block's end carries into the next.
//! Every byte is read once.
//!
//! After RipcuBAN/victory-fork (branch win10-playable) `changed_runs_wide`
//! and `VICTORY_CHANGED_RUNS`: "3.8 ms less work a frame on the submitting
//! thread at equal draws; the frame's gain is inside the noise" (that
//! fork's PC, 3,300-4,100 draws, frames of about 100 ms). Its timing on
//! 48 MB against the walk: all equal 4.3 against 4.3 ms; all differing 4
//! against 12; one byte in 64 differing 14 against 21; 12 of every 16
//! differing 24 against 34. Written here for this tree: AVX2 where the
//! processor has it, and a portable form for others.
//!
//! No Windows types: the tests run on any x86-64 host.

/// The runs where `now` differs from `was` (over the shorter length), as
/// (offset, bytes) in order: every differing byte is in a run, no equal
/// byte is, and no two runs touch. The same runs as a byte walk.
pub(crate) fn changed(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    runs_into(&now[..n], Some(&was[..n]), &mut runs);
    runs
}

/// The runs of bytes of `mask` that are not zero, pushed onto `runs` as
/// (offset, bytes) in order.
pub(crate) fn nonzero_into(mask: &[u8], runs: &mut Vec<(usize, usize)>) {
    runs_into(mask, None, runs);
}

/// `a` against `b`, or against zeros: the fastest form the processor has.
fn runs_into(a: &[u8], b: Option<&[u8]>, runs: &mut Vec<(usize, usize)>) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has AVX2.
            unsafe { runs_avx2(a, b, runs) };
        } else {
            runs_sse2(a, b, runs);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    runs_scalar(a, b, runs);
}

/// # Safety
/// AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn runs_avx2(a: &[u8], b: Option<&[u8]>, runs: &mut Vec<(usize, usize)>) {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_si256();
    let other = |at: usize, k: usize| match b {
        // SAFETY: the walk asks for whole blocks inside both slices.
        Some(b) => unsafe { _mm256_loadu_si256(b.as_ptr().add(at + 32 * k).cast()) },
        None => zero,
    };
    walk(
        a.len(),
        |at| {
            // SAFETY: `at + 64 <= a.len()` (and `b`'s, of the same length).
            let (lo, hi) = unsafe {
                (
                    _mm256_cmpeq_epi8(_mm256_loadu_si256(a.as_ptr().add(at).cast()), other(at, 0)),
                    _mm256_cmpeq_epi8(_mm256_loadu_si256(a.as_ptr().add(at + 32).cast()), other(at, 1)),
                )
            };
            let equal = u64::from(_mm256_movemask_epi8(lo) as u32) | u64::from(_mm256_movemask_epi8(hi) as u32) << 32;
            !equal
        },
        |i| b.map_or(0, |b| b[i]) != a[i],
        runs,
    );
}

/// SSE2, which every x86-64 processor has.
#[cfg(target_arch = "x86_64")]
fn runs_sse2(a: &[u8], b: Option<&[u8]>, runs: &mut Vec<(usize, usize)>) {
    use std::arch::x86_64::*;
    walk(
        a.len(),
        |at| {
            let mut equal = 0u64;
            for k in 0..4 {
                // SAFETY: `at + 64 <= a.len()` (and `b`'s, of the same
                // length); unaligned loads. SSE2 is part of x86-64.
                let same = unsafe {
                    let x = _mm_loadu_si128(a.as_ptr().add(at + 16 * k).cast());
                    let y = match b {
                        Some(b) => _mm_loadu_si128(b.as_ptr().add(at + 16 * k).cast()),
                        None => _mm_setzero_si128(),
                    };
                    _mm_movemask_epi8(_mm_cmpeq_epi8(x, y)) as u32 & 0xffff
                };
                equal |= u64::from(same) << (16 * k);
            }
            !equal
        },
        |i| b.map_or(0, |b| b[i]) != a[i],
        runs,
    );
}

/// Without vector instructions: eight bytes at a time as a word, the bytes
/// that are not zero of their difference gathered into eight bits.
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
fn runs_scalar(a: &[u8], b: Option<&[u8]>, runs: &mut Vec<(usize, usize)>) {
    const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let word = |s: &[u8], at: usize| u64::from_le_bytes(s[at..at + 8].try_into().unwrap());
    walk(
        a.len(),
        |at| {
            let mut differ = 0u64;
            for k in 0..8 {
                let x = word(a, at + 8 * k) ^ b.map_or(0, |b| word(b, at + 8 * k));
                // The top bit of each byte of `x` that is not zero.
                let high = ((x & LOW).wrapping_add(LOW) | x) & !LOW;
                // Bit 8j to bit 56+j, for each j, then the top byte.
                differ |= ((high >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (8 * k);
            }
            differ
        },
        |i| b.map_or(0, |b| b[i]) != a[i],
        runs,
    );
}

/// The runs over `n` bytes: `block(at)` is the mask of the 64 bytes from
/// `at` (bit `k`: byte `at + k` differs), `byte(i)` whether byte `i`
/// differs, for the tail of under 64.
#[inline(always)]
fn walk(n: usize, block: impl Fn(usize) -> u64, byte: impl Fn(usize) -> bool, runs: &mut Vec<(usize, usize)>) {
    // The first byte of a run not yet ended.
    let mut open: Option<usize> = None;
    let mut at = 0;
    while at + 64 <= n {
        let mut differ = block(at);
        if let Some(first) = open {
            // The open run goes on through the block's first differing
            // bytes.
            let on = differ.trailing_ones();
            if on == 64 {
                at += 64;
                continue;
            }
            runs.push((first, at + on as usize - first));
            open = None;
            differ &= u64::MAX << on;
        }
        while differ != 0 {
            let from = differ.trailing_zeros();
            let to = from + (differ >> from).trailing_ones();
            if to == 64 {
                open = Some(at + from as usize);
                break;
            }
            runs.push((at + from as usize, (to - from) as usize));
            differ &= u64::MAX << to;
        }
        at += 64;
    }
    for i in at..n {
        match (open, byte(i)) {
            (None, true) => open = Some(i),
            (Some(first), false) => {
                runs.push((first, i - first));
                open = None;
            }
            _ => {}
        }
    }
    if let Some(first) = open {
        runs.push((first, n - first));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The runs a walk byte by byte finds.
    fn by_bytes(a: &[u8], b: Option<&[u8]>) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for i in 0..a.len() {
            if a[i] != b.map_or(0, |b| b[i]) {
                match runs.last_mut() {
                    Some(last) if last.0 + last.1 == i => last.1 += 1,
                    _ => runs.push((i, 1)),
                }
            }
        }
        runs
    }

    type Form = fn(&[u8], Option<&[u8]>, &mut Vec<(usize, usize)>);

    /// Every form the processor can run, with its name.
    fn forms() -> Vec<(&'static str, Form)> {
        let mut forms: Vec<(&'static str, Form)> = vec![("scalar", runs_scalar)];
        #[cfg(target_arch = "x86_64")]
        {
            forms.push(("sse2", runs_sse2));
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: the processor has AVX2.
                forms.push(("avx2", |a, b, runs| unsafe { runs_avx2(a, b, runs) }));
            }
        }
        forms
    }

    /// A small generator of its own (xorshift), so the test needs no crate.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    #[test]
    fn masked_runs_are_the_ones_a_walk_byte_by_byte_finds() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for round in 0..3000 {
            // Lengths around the 64-byte blocks, and pages.
            let n = match round % 4 {
                0 => (random.next() % 200) as usize,
                1 => 64 * (random.next() % 6) as usize + (random.next() % 3) as usize,
                _ => (random.next() % 4500) as usize,
            };
            let was: Vec<u8> = (0..n).map(|_| random.next() as u8).collect();
            let mut now = was.clone();
            // Sparse bytes, short runs, long runs over block edges, or
            // nearly everything.
            match round % 5 {
                0 => {}
                4 => {
                    for b in &mut now {
                        if !random.next().is_multiple_of(8) {
                            *b = b.wrapping_add(1);
                        }
                    }
                }
                kind => {
                    for _ in 0..1 + random.next() % 20 {
                        if n == 0 {
                            break;
                        }
                        let at = (random.next() as usize) % n;
                        let most = [1, 9, 200, 1000][kind as usize - 1];
                        let len = (1 + (random.next() as usize) % most).min(n - at);
                        for b in &mut now[at..at + len] {
                            *b ^= 1 + (random.next() % 255) as u8;
                        }
                    }
                }
            }
            let want = by_bytes(&now, Some(&was));
            assert_eq!(changed(&now, &was), want, "round {round}");
            for (name, form) in forms() {
                let mut runs = Vec::new();
                form(&now, Some(&was), &mut runs);
                assert_eq!(runs, want, "{name}, round {round}");
                // Against zeros: the bytes that are not zero.
                runs.clear();
                form(&now, None, &mut runs);
                assert_eq!(runs, by_bytes(&now, None), "{name} against zeros, round {round}");
            }
            let mut runs = vec![(1, 1)];
            nonzero_into(&now, &mut runs);
            assert_eq!(runs[1..], by_bytes(&now, None), "pushed after what was there, round {round}");
        }
    }

    #[test]
    fn edges() {
        assert!(changed(&[], &[]).is_empty());
        // Of different lengths: the shorter one's.
        assert_eq!(changed(&[1, 2, 3], &[1, 0]), [(1, 1)]);
        let zeros = [0u8; 256];
        for len in [1, 63, 64, 65, 127, 128, 129, 256] {
            let ones = vec![1u8; len];
            assert_eq!(changed(&ones, &zeros[..len]), [(0, len)], "{len}");
            assert!(changed(&zeros[..len], &zeros[..len]).is_empty(), "{len}");
        }
        // A run ending on a block's last byte, one starting on the next
        // block's first, and one carried over two blocks.
        let mut now = [0u8; 256];
        now[60..64].fill(1);
        now[65] = 1;
        now[100..200].fill(1);
        assert_eq!(changed(&now, &zeros), [(60, 4), (65, 1), (100, 100)]);
    }
}
