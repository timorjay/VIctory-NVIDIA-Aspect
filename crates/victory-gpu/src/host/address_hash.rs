//! The rounds of [`super::AddressHash`], and its bytes eight at a time
//! (`VICTORY_HASH_WIDE=1`; off by default). Pure but for the switch's read.
//!
//! A slice of integers (an array key such as a view record's `[u32; 3]`, or
//! a description's `[u32; 14]`) reaches a hasher as one byte slice. Taken a
//! byte a round, as before, a `[u32; 14]` is 56 multiplies; eight bytes a
//! round, seven. The few bytes left over are taken in one round together
//! with how many they are, so that `"ab"` and `"ab\0"` stay apart.
//!
//! Adapted from vilocity 243a320 (PR #44, INFIERNOXIII), itself after
//! Whiplash-NVIDIA's `fast.rs`; GPL-3.0-or-later.
//!
//! The switch is read once for the run and never in-run: a table's keys are
//! found by the hash they were put in under, so the hash may not change
//! while a table holds any. It is off by default because the order some of
//! these tables are walked in follows the hash (the kept views' places
//! handed back in `stamped::Cache::drop_where`, for one), and with it off
//! every hash, and so every such order, is the one of before.

use std::sync::OnceLock;

/// The multiplier of a round (the golden ratio's fraction, 2^64 / phi).
const K: u64 = 0x9E37_79B9_7F4A_7C15;

/// Whether byte slices are taken eight bytes a round (`VICTORY_HASH_WIDE`),
/// read once for the run.
pub(crate) fn wide() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HASH_WIDE"))
}

/// One round: the state with `n` taken in.
#[inline]
pub(crate) fn mix(state: u64, n: u64) -> u64 {
    let h = (state.rotate_left(5) ^ n).wrapping_mul(K);
    h ^ (h >> 32)
}

/// `bytes` taken one byte a round (the hash of before).
#[inline]
pub(crate) fn narrow(mut state: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        state = mix(state, u64::from(b));
    }
    state
}

/// `bytes` taken eight a round (little-endian words), the remainder (one to
/// seven bytes) in one more round with its length in the top byte, which
/// its bytes never reach, and a last round of the slice's length.
#[inline]
pub(crate) fn wide_bytes(mut state: u64, bytes: &[u8]) -> u64 {
    let mut words = bytes.chunks_exact(8);
    for word in &mut words {
        let mut w = [0u8; 8];
        w.copy_from_slice(word);
        state = mix(state, u64::from_le_bytes(w));
    }
    let rest = words.remainder();
    if !rest.is_empty() {
        let mut w = [0u8; 8];
        w[..rest.len()].copy_from_slice(rest);
        state = mix(state, u64::from_le_bytes(w) ^ ((rest.len() as u64) << 56));
    }
    // One more round, of the length: a last word whose low bits are all
    // alike (records 64 apart) left the low bits, a table's buckets, too
    // little mixed (897 of 1,024 buckets for 4,096 keys, against some 1,005
    // at random).
    mix(state, bytes.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::{mix, narrow, wide_bytes};
    use std::collections::HashSet;
    use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};

    /// `AddressHash` with the switch on, whatever the environment says.
    #[derive(Default)]
    struct Wide(u64);

    impl Hasher for Wide {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0 = wide_bytes(self.0, bytes);
        }
        fn write_usize(&mut self, n: usize) {
            self.0 = mix(self.0, n as u64);
        }
        fn write_u64(&mut self, n: u64) {
            self.write_usize(n as usize);
        }
        fn write_u32(&mut self, n: u32) {
            self.write_usize(n as usize);
        }
    }

    fn wide_hash<T: Hash>(key: &T) -> u64 {
        BuildHasherDefault::<Wide>::default().hash_one(key)
    }

    /// How many of `buckets` (a power of two) the hashes' low bits reach,
    /// and how many of the 128 values their top seven bits take (what a
    /// `HashMap` finds a key's group and its tag by).
    fn reach(hashes: &[u64], buckets: u64) -> (usize, usize) {
        let low: HashSet<u64> = hashes.iter().map(|h| h & (buckets - 1)).collect();
        let top: HashSet<u64> = hashes.iter().map(|h| h >> 57).collect();
        (low.len(), top.len())
    }

    /// The narrow form is the hash of before: a byte a round.
    #[test]
    fn narrow_is_a_byte_a_round() {
        let bytes = [1u8, 2, 3, 250, 0, 7, 9, 11, 13, 17, 19];
        let mut state = 0x1234_5678;
        for &b in &bytes {
            state = mix(state, u64::from(b));
        }
        assert_eq!(narrow(0x1234_5678, &bytes), state);
        assert_eq!(narrow(42, &[]), 42);
        assert_eq!(wide_bytes(42, &[]), mix(42, 0));
    }

    /// Whole words are a round each, in order: two words are not the same
    /// as the two swapped.
    #[test]
    fn words_are_a_round_each() {
        let a = 0x0102_0304_0506_0708u64;
        let b = 0x1112_1314_1516_1718u64;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&a.to_le_bytes());
        bytes.extend_from_slice(&b.to_le_bytes());
        assert_eq!(wide_bytes(5, &bytes), mix(mix(mix(5, a), b), 16));
        let mut swapped = Vec::new();
        swapped.extend_from_slice(&b.to_le_bytes());
        swapped.extend_from_slice(&a.to_le_bytes());
        assert_ne!(wide_bytes(5, &bytes), wide_bytes(5, &swapped));
    }

    /// A remainder is taken with its length: bytes and the same bytes with
    /// zeros after them hash apart, at every length up to a word.
    #[test]
    fn a_remainder_keeps_its_length() {
        for len in 0..8usize {
            let short: Vec<u8> = (0..len as u8).map(|b| b + 0x61).collect();
            let mut long = short.clone();
            long.push(0);
            assert_ne!(wide_bytes(0, &short), wide_bytes(0, &long), "{len}");
        }
        // "ab" and "ab\0" with a whole word before them.
        assert_ne!(wide_bytes(0, b"01234567ab"), wide_bytes(0, b"01234567ab\0"));
        // A remainder of zeros is not nothing.
        assert_ne!(wide_bytes(0, &[0]), wide_bytes(0, &[]));
    }

    /// Descriptions (`[u32; 14]`) that differ in one word, each word in
    /// turn, hash apart and spread over a table's buckets and tags; so do
    /// view records (`[u32; 3]`) that differ in any one of their words.
    #[test]
    fn descriptions_and_records_spread() {
        let base: [u32; 14] = [3, 0, 0, 0, 1920, 0, 1080, 65537, 28, 1, 0, 256, 8_294_400, 0];
        for word in 0..14 {
            let hashes: Vec<u64> = (0..4096u32)
                .map(|k| {
                    let mut d = base;
                    d[word] = d[word].wrapping_add(k);
                    wide_hash(&d)
                })
                .collect();
            let distinct: HashSet<u64> = hashes.iter().copied().collect();
            assert_eq!(distinct.len(), hashes.len(), "word {word}: hashes alike");
            let (low, top) = reach(&hashes, 1024);
            // At random, some 1,005 of 1,024 buckets and all 128 tags.
            assert!(low >= 900, "word {word}: {low} of 1024 buckets");
            assert!(top >= 96, "word {word}: {top} of 128 tags");
        }
        for word in 0..3 {
            let hashes: Vec<u64> = (0..4096u32)
                .map(|k| {
                    let mut r = [0x0040_0000u32, 0x2000, 7];
                    r[word] = r[word].wrapping_add(k.wrapping_mul(64));
                    wide_hash(&r)
                })
                .collect();
            let distinct: HashSet<u64> = hashes.iter().copied().collect();
            assert_eq!(distinct.len(), hashes.len(), "record word {word}: hashes alike");
            let (low, top) = reach(&hashes, 1024);
            assert!(low >= 900, "record word {word}: {low} of 1024 buckets");
            assert!(top >= 96, "record word {word}: {top} of 128 tags");
        }
    }

    /// With the switch off (the default, and the environment tests run
    /// in), `AddressHash` is the hash of before.
    #[test]
    fn address_hash_off_is_the_old_one() {
        if std::env::var_os("VICTORY_HASH_WIDE").is_some() {
            return;
        }
        let key: [u32; 3] = [0x0040_0000, 0x2000, 7];
        let built = BuildHasherDefault::<crate::host::AddressHash>::default().hash_one(key);
        let mut state = mix(0, 3);
        for w in key {
            for b in w.to_ne_bytes() {
                state = mix(state, u64::from(b));
            }
        }
        assert_eq!(built, state);
    }
}
