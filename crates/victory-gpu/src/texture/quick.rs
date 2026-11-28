//! A faster content hash of a texture's memory (`VICTORY_TEXTURE_XXH`,
//! [`super::wide_digest`]) and a faster test for memory all of zeros.
//!
//! [`digest_wide`] is built as XXH3's long-input loop is (Cyan4973/xxHash,
//! `XXH3_accumulate_512` and `XXH3_scrambleAcc`; PCSX2, PPSSPP since PR 21808
//! and Vita3K hash texture memory with XXH3): eight 64-bit lanes; each 64
//! bytes add `lo32(word ^ key) * hi32(word ^ key)` to a word's own lane and
//! the word itself to its neighbour's; the lanes are scrambled every 16
//! stripes; two merges of folded 64x64 products make 128 bits. Its key is its
//! own (from splitmix64), so it is not XXH3 and gives other values: it is
//! only ever compared with digests of the same run, in memory. The lanes run
//! as two AVX2 registers (four SSE2 ones where the processor has no AVX2,
//! every x86-64 has SSE2); every way gives the same value (the tests
//! below).
//!
//! Measured on a 2.3 GHz Xeon VM against the tree's [`super::digest`]
//! (four lanes of scalar 64x64 multiplications, compute-bound), the best of
//! five each, noisy: 256 KiB in cache 38 GB/s against 15-23 (about 2.3x);
//! 4 MiB 12-29 against 10-20 (1.2-1.5x); 64 MiB from memory 4.8-6.6 against
//! 3.5-5.2 (1.3x). Research report 18 had the digest at 1.6-2.8x slower than
//! such an accumulate.

const PRIME32_1: u64 = 0x9e37_79b1;
const PRIME64_1: u64 = 0x9e37_79b1_85eb_ca87;
const PRIME64_2: u64 = 0xc2b2_ae3d_27d4_eb4f;
/// Stripes of 64 bytes between two scrambles of the lanes.
const STRIPES: usize = 16;

/// 24 words of key (XXH3's 192 bytes), from splitmix64.
static SECRET: [u64; 24] = {
    let mut s = [0u64; 24];
    let mut x = 0x5a17_e5ed_0fc0_ffee_u64;
    let mut i = 0;
    while i < 24 {
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        s[i] = z ^ (z >> 31);
        i += 1;
    }
    s
};

/// One stripe (64 bytes) into the lanes.
#[inline(always)]
fn stripe(acc: &mut [u64; 8], data: &[u8], key: &[u64]) {
    for i in 0..8 {
        let word = u64::from_le_bytes(data[8 * i..8 * i + 8].try_into().unwrap_or([0; 8]));
        let k = word ^ key[i];
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(word);
        acc[i] = acc[i].wrapping_add((k & 0xffff_ffff) * (k >> 32));
    }
}

/// Every stripe of `bytes` (a multiple of 64 long) into the lanes; returns
/// the stripes since the last scramble.
fn lanes_plain(acc: &mut [u64; 8], bytes: &[u8]) -> usize {
    let mut s = 0;
    for data in bytes.chunks_exact(64) {
        stripe(acc, data, &SECRET[s..s + 8]);
        s += 1;
        if s == STRIPES {
            s = 0;
            for (i, a) in acc.iter_mut().enumerate() {
                *a = (*a ^ (*a >> 47) ^ SECRET[16 + i]).wrapping_mul(PRIME32_1);
            }
        }
    }
    s
}

/// [`lanes_plain`] in two AVX2 registers of four lanes.
///
/// # Safety
/// The processor has AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn lanes_avx2(acc: &mut [u64; 8], bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;
    let (p, key) = (bytes.as_ptr(), SECRET.as_ptr());
    // SAFETY: eight words each in `acc` and `SECRET` (24, of which a stripe
    // reads `s..s + 8` and a scramble `16..24`); whole stripes of `bytes`.
    unsafe {
        let mut a = [_mm256_loadu_si256(acc.as_ptr().cast()), _mm256_loadu_si256(acc.as_ptr().add(4).cast())];
        let prime = _mm256_set1_epi64x(PRIME32_1 as i64);
        let mut s = 0;
        for n in 0..bytes.len() / 64 {
            for (j, a) in a.iter_mut().enumerate() {
                let d = _mm256_loadu_si256(p.add(64 * n + 32 * j).cast());
                let dk = _mm256_xor_si256(d, _mm256_loadu_si256(key.add(s + 4 * j).cast()));
                // Each lane's high half times its low half; the word to the
                // neighbouring lane.
                let product = _mm256_mul_epu32(dk, _mm256_shuffle_epi32::<0x31>(dk));
                *a = _mm256_add_epi64(*a, _mm256_add_epi64(product, _mm256_shuffle_epi32::<0x4e>(d)));
            }
            s += 1;
            if s == STRIPES {
                s = 0;
                for (j, a) in a.iter_mut().enumerate() {
                    let x = _mm256_xor_si256(_mm256_xor_si256(*a, _mm256_srli_epi64::<47>(*a)), _mm256_loadu_si256(key.add(16 + 4 * j).cast()));
                    let low = _mm256_mul_epu32(x, prime);
                    let high = _mm256_slli_epi64::<32>(_mm256_mul_epu32(_mm256_srli_epi64::<32>(x), prime));
                    *a = _mm256_add_epi64(low, high);
                }
            }
        }
        _mm256_storeu_si256(acc.as_mut_ptr().cast(), a[0]);
        _mm256_storeu_si256(acc.as_mut_ptr().add(4).cast(), a[1]);
        s
    }
}

/// [`lanes_plain`] in four SSE2 registers of two lanes.
#[cfg(target_arch = "x86_64")]
fn lanes_sse2(acc: &mut [u64; 8], bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;
    let (p, key) = (bytes.as_ptr(), SECRET.as_ptr());
    // SAFETY: SSE2 is part of x86-64; the words and stripes as in
    // [`lanes_avx2`].
    unsafe {
        let mut a = [0, 2, 4, 6].map(|i| _mm_loadu_si128(acc.as_ptr().add(i).cast()));
        let prime = _mm_set1_epi64x(PRIME32_1 as i64);
        let mut s = 0;
        for n in 0..bytes.len() / 64 {
            for (j, a) in a.iter_mut().enumerate() {
                let d = _mm_loadu_si128(p.add(64 * n + 16 * j).cast());
                let dk = _mm_xor_si128(d, _mm_loadu_si128(key.add(s + 2 * j).cast()));
                let product = _mm_mul_epu32(dk, _mm_shuffle_epi32::<0x31>(dk));
                *a = _mm_add_epi64(*a, _mm_add_epi64(product, _mm_shuffle_epi32::<0x4e>(d)));
            }
            s += 1;
            if s == STRIPES {
                s = 0;
                for (j, a) in a.iter_mut().enumerate() {
                    let x = _mm_xor_si128(_mm_xor_si128(*a, _mm_srli_epi64::<47>(*a)), _mm_loadu_si128(key.add(16 + 2 * j).cast()));
                    let low = _mm_mul_epu32(x, prime);
                    let high = _mm_slli_epi64::<32>(_mm_mul_epu32(_mm_srli_epi64::<32>(x), prime));
                    *a = _mm_add_epi64(low, high);
                }
            }
        }
        for (j, a) in a.iter().enumerate() {
            _mm_storeu_si128(acc.as_mut_ptr().add(2 * j).cast(), *a);
        }
        s
    }
}

/// The 128-bit digest of `bytes`, its lanes run plainly (`how` 0), in SSE2
/// (1) or in AVX2 where there is AVX2 (2): the same value every way.
pub(crate) fn digest_wide_with(bytes: &[u8], how: u8) -> u128 {
    let mut acc = [
        PRIME32_1,
        PRIME64_1,
        PRIME64_2,
        0x1656_6791_9e37_79f9,
        0x85eb_ca77_c2b2_ae63,
        0x27d4_eb2f_1656_67c5,
        0x61c8_8647,
        0x2545_f491_4f6c_dd1d,
    ];
    let whole = bytes.len() / 64 * 64;
    let s = match how {
        // SAFETY: the processor has AVX2.
        #[cfg(target_arch = "x86_64")]
        2 if std::is_x86_feature_detected!("avx2") => unsafe { lanes_avx2(&mut acc, &bytes[..whole]) },
        #[cfg(target_arch = "x86_64")]
        1 | 2 => lanes_sse2(&mut acc, &bytes[..whole]),
        _ => lanes_plain(&mut acc, &bytes[..whole]),
    };
    // The last bytes, padded with zeros (the length tells them apart).
    let mut last = [0u8; 64];
    last[..bytes.len() - whole].copy_from_slice(&bytes[whole..]);
    stripe(&mut acc, &last, &SECRET[s + 1..s + 9]);
    let fold = |a: u64, b: u64| {
        let p = u128::from(a) * u128::from(b);
        p as u64 ^ (p >> 64) as u64
    };
    let merge = |start: u64, at: usize| {
        let mut h = start;
        for i in 0..4 {
            h = h.wrapping_add(fold(acc[2 * i] ^ SECRET[at + 2 * i], acc[2 * i + 1] ^ SECRET[at + 2 * i + 1]));
        }
        // XXH3's avalanche.
        h ^= h >> 37;
        h = h.wrapping_mul(0x1656_6791_9e37_79f9);
        h ^ (h >> 32)
    };
    let len = bytes.len() as u64;
    let low = merge(len.wrapping_mul(PRIME64_1), 3);
    let high = merge(!len.wrapping_mul(PRIME64_2), 11);
    u128::from(high) << 64 | u128::from(low)
}

/// [`digest_wide_with`], the fastest way the processor has.
pub(crate) fn digest_wide(bytes: &[u8]) -> u128 {
    digest_wide_with(bytes, 2)
}

/// Whether every byte of `bytes` is zero, 64 bytes ORed at a time: the same
/// answer as `bytes.iter().all(|&b| b == 0)`, which ran at 3.8-6 GB/s
/// against 87-124 GB/s for this (research report 18, and again on a 2.3 GHz
/// Xeon VM, 256 KiB to 64 MiB). Stops at the first chunk with a byte set.
pub(crate) fn all_zero(bytes: &[u8]) -> bool {
    let mut chunks = bytes.chunks_exact(64);
    for chunk in &mut chunks {
        let mut or = 0u64;
        for word in chunk.chunks_exact(8) {
            or |= u64::from_le_bytes(word.try_into().unwrap_or([0; 8]));
        }
        if or != 0 {
            return false;
        }
    }
    chunks.remainder().iter().all(|&b| b == 0)
}

#[cfg(test)]
mod tests {
    use super::{all_zero, digest_wide_with};

    /// Every way of running the lanes gives the same digest, at every
    /// length around a stripe and a scramble.
    #[test]
    fn every_way_gives_the_same_digest() {
        let mut x = 3u64;
        let data: Vec<u8> = (0..70_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        for n in (0..70_000).step_by(97).chain([0, 1, 63, 64, 65, 1023, 1024, 1025, 65_536]) {
            let d = [0u8, 1, 2].map(|how| digest_wide_with(&data[..n], how));
            assert!(d[0] == d[1] && d[1] == d[2], "{n} bytes");
        }
    }

    /// The same answers as a byte at a time.
    #[test]
    fn zeros_are_found_as_byte_by_byte() {
        for n in [0usize, 1, 63, 64, 65, 200, 4096] {
            let mut bytes = vec![0u8; n];
            assert!(all_zero(&bytes));
            for at in 0..n {
                bytes[at] = 1;
                assert!(!all_zero(&bytes), "{n} {at}");
                bytes[at] = 0;
            }
        }
    }
}
