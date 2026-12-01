//! The views of lists' tables kept for every recording thread, from one
//! frame to the next (`VICTORY_VIEWS_SHARED`, `super::views_shared`):
//! which shard a record's view is kept in, which entry it finds there, and
//! when an entry is let go. Pure: its tests run anywhere.
//!
//! `VICTORY_VIEW_STAMPS` (`super::stamped`) kept such views per thread and
//! measured slower (+1.07 +- 0.61 ms of frame, CPU-WORK-2 run 2; no run
//! logged its frame line). From its code, why it could not pay:
//! - A thread kept 4,096 views, and the title's five recording threads make
//!   about 23,000 a frame (the listed line), some 4,600 each. Once its
//!   places were full, `stamped::Cache::store` made room by dropping every
//!   entry not used in the frame so far: at the start of each frame the
//!   first view made let go of nearly all the views of the frame before,
//!   before any was looked for. A working set just past the places gave
//!   almost no copies, and each miss paid for keeping its view too.
//! - Per thread: the threads record other lists from one frame to the next
//!   (about 90 switches of a thread to another recording a frame), so each
//!   thread needed the views of every list, and a view one thread made was
//!   made again by the others.
//!
//! Here there is one keeping for all threads: a view any thread made is
//! copied by all of them. It has [`SHARDS`] shards of [`PER_SHARD`]
//! entries (65,536, near three times a frame's views if no two were the
//! same), each behind a lock of its own that a look holds for the copy of
//! one or two descriptors. Room is made by letting one entry go, the one
//! used longest ago, never every entry of earlier frames; entries no
//! recording used for [`AGE`] frames are let go, so what an entry holds
//! alive lives no longer than that after its last use.
//!
//! Whether a kept view may be copied is said by its stamp, the one
//! `VICTORY_VIEW_STAMPS` keeps (`super::Stamp`, `super::stamp_holds`):
//! what the view was made from, read on the thread that made it, and the
//! same for every thread (copies' ids and counts that every change moves,
//! a texture's host copy's serial). A look copies an entry's descriptors
//! under the shard's lock and the stamp is looked at after it is let go:
//! an entry never changes while it is kept (a store for the same record is
//! another entry, with its own serial), so the descriptors copied are the
//! ones the stamp is of. A stamp renewed, or found no longer to hold, is
//! put back, or the entry let go, only if the entry is still that one
//! ([`Shard::renew`], [`Shard::let_go`] by serial).

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};

/// Shards (a power of two).
pub(crate) const SHARDS: usize = 64;
/// Entries a shard keeps.
pub(crate) const PER_SHARD: u32 = 1024;
/// Frames an entry no recording used stays.
pub(crate) const AGE: u64 = 4;

/// The shard the view a record's words name is kept in (the tag, word 0,
/// is the same for all).
pub(crate) fn shard_of(words: &[u32; 3]) -> usize {
    let key = u64::from(words[1]) | u64::from(words[2]) << 32;
    let mixed = (key ^ (key >> 29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (mixed >> (64 - SHARDS.trailing_zeros())) as usize
}

struct Entry<S, V> {
    /// Its place in the shard: slots `2 * at` (the view) and `2 * at + 1`
    /// (its raw twin) of the shard's part of the heap.
    at: u32,
    /// Tells this entry from another kept for the same record later.
    serial: u64,
    stamp: S,
    value: V,
    /// The frame a recording used it last.
    used: u64,
}

/// What [`Shard::look`] found.
pub(crate) struct Found<'a, S, V> {
    pub(crate) at: u32,
    pub(crate) serial: u64,
    pub(crate) stamp: &'a S,
    pub(crate) value: &'a V,
}

/// One shard: views by record (`K`), each with its stamp (`S`) and what
/// the caller keeps beside it (`V`), in at most `most` places.
pub(crate) struct Shard<K, S, V, H> {
    entries: HashMap<K, Entry<S, V>, H>,
    /// Places given back.
    free: Vec<u32>,
    /// Places never given out are those from here on.
    next: u32,
    most: u32,
    /// The frame entries were last aged at.
    frame: u64,
    serial: u64,
    /// What entries let go held, for the caller to drop once it let the
    /// shard's lock go ([`Shard::take_gone`]).
    gone: Vec<V>,
    /// Entries let go since [`Shard::take_gone`]: for age, for room.
    let_go: [u64; 2],
}

impl<K: Hash + Eq + Clone, S, V, H: BuildHasher + Default> Shard<K, S, V, H> {
    pub(crate) fn new(most: u32) -> Self {
        Shard {
            entries: HashMap::default(),
            free: Vec::new(),
            next: 0,
            most,
            frame: 0,
            serial: 0,
            gone: Vec::new(),
            let_go: [0; 2],
        }
    }

    /// Entries kept.
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The entry of `key`, now used in `frame`; entries no recording used
    /// for [`AGE`] frames before `frame` are let go first.
    pub(crate) fn look(&mut self, key: &K, frame: u64) -> Option<Found<'_, S, V>> {
        self.age(frame);
        let entry = self.entries.get_mut(key)?;
        entry.used = entry.used.max(frame);
        Some(Found {
            at: entry.at,
            serial: entry.serial,
            stamp: &entry.stamp,
            value: &entry.value,
        })
    }

    /// The stamp of `key`'s entry renewed, if it is still the entry
    /// `serial` names.
    pub(crate) fn renew(&mut self, key: &K, serial: u64, stamp: S) -> bool {
        match self.entries.get_mut(key) {
            Some(entry) if entry.serial == serial => {
                entry.stamp = stamp;
                true
            }
            _ => false,
        }
    }

    /// `key`'s entry let go (its stamp no longer holds), if it is still the
    /// entry `serial` names.
    pub(crate) fn let_go(&mut self, key: &K, serial: u64) -> bool {
        if self.entries.get(key).is_none_or(|entry| entry.serial != serial) {
            return false;
        }
        if let Some(entry) = self.entries.remove(key) {
            self.free.push(entry.at);
            self.gone.push(entry.value);
        }
        true
    }

    /// Keeps `value`, made from what `stamp` says, for `key` in `frame`
    /// (in place of the entry it had); its place, which the caller writes
    /// the view's descriptors to before it lets the shard's lock go. When
    /// every place is taken, the entry used longest ago is let go for it.
    /// `None` only for a shard of no places.
    pub(crate) fn store(&mut self, key: K, stamp: S, value: V, frame: u64) -> Option<u32> {
        self.age(frame);
        self.serial += 1;
        let serial = self.serial;
        if let Some(entry) = self.entries.get_mut(&key) {
            // (Its place again: no one reads it but under this lock.)
            let old = std::mem::replace(&mut entry.value, value);
            entry.stamp = stamp;
            entry.serial = serial;
            entry.used = frame;
            let at = entry.at;
            self.gone.push(old);
            return Some(at);
        }
        let at = match self.free.pop() {
            Some(at) => at,
            None if self.next < self.most => {
                self.next += 1;
                self.next - 1
            }
            None => {
                let oldest = self.entries.iter().min_by_key(|(_, entry)| entry.used).map(|(key, _)| key.clone())?;
                let entry = self.entries.remove(&oldest)?;
                self.gone.push(entry.value);
                self.let_go[1] += 1;
                entry.at
            }
        };
        self.entries.insert(key, Entry { at, serial, stamp, value, used: frame });
        Some(at)
    }

    /// Every entry let go (the switch turned off).
    pub(crate) fn clear(&mut self) {
        for (_, entry) in self.entries.drain() {
            self.free.push(entry.at);
            self.gone.push(entry.value);
        }
    }

    /// What entries let go held, and how many were let go for age and for
    /// room, since the last take.
    pub(crate) fn take_gone(&mut self) -> (Vec<V>, [u64; 2]) {
        (std::mem::take(&mut self.gone), std::mem::take(&mut self.let_go))
    }

    /// Lets go of the entries no recording used for [`AGE`] frames before
    /// `frame`, once a frame.
    fn age(&mut self, frame: u64) {
        if frame <= self.frame {
            return;
        }
        self.frame = frame;
        let old = self.entries.extract_if(|_, entry| entry.used.saturating_add(AGE) <= frame);
        for (_, entry) in old {
            self.free.push(entry.at);
            self.gone.push(entry.value);
            self.let_go[0] += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AGE, SHARDS, Shard, shard_of};

    type Plain = std::collections::hash_map::RandomState;

    fn shard(most: u32) -> Shard<u32, u64, &'static str, Plain> {
        Shard::new(most)
    }

    #[test]
    fn a_kept_view_is_found_by_its_record() {
        let mut s = shard(4);
        assert!(s.look(&1, 0).is_none());
        let at = s.store(1, 7, "a", 0).unwrap();
        let found = s.look(&1, 0).unwrap();
        assert_eq!((found.at, *found.stamp, *found.value), (at, 7, "a"));
        assert!(s.look(&2, 0).is_none());
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn a_stamp_is_renewed_and_an_entry_let_go_only_while_it_is_the_one_looked_at() {
        let mut s = shard(4);
        s.store(1, 7, "a", 0);
        let looked = s.look(&1, 0).unwrap().serial;
        assert!(s.renew(&1, looked, 9));
        assert_eq!(*s.look(&1, 0).unwrap().stamp, 9);
        // Another thread keeps a new view for the record meanwhile: the
        // first look's renewal and letting go are of an entry that is gone.
        let at = s.store(1, 11, "b", 0).unwrap();
        assert!(!s.renew(&1, looked, 13));
        assert!(!s.let_go(&1, looked));
        let found = s.look(&1, 0).unwrap();
        assert_eq!((found.at, *found.stamp, *found.value), (at, 11, "b"));
        let newer = found.serial;
        assert!(s.let_go(&1, newer));
        assert!(s.look(&1, 0).is_none());
        // What they held goes to the caller: "a" replaced, "b" let go.
        let (gone, counts) = s.take_gone();
        assert_eq!(gone, ["a", "b"]);
        assert_eq!(counts, [0, 0]);
        // The place is given out again.
        assert_eq!(s.store(2, 0, "c", 0), Some(at));
    }

    #[test]
    fn a_record_kept_again_keeps_its_place() {
        let mut s = shard(2);
        let at = s.store(1, 0, "a", 0).unwrap();
        assert_eq!(s.store(1, 1, "b", 0), Some(at));
        assert_eq!(s.len(), 1);
        assert_eq!(*s.look(&1, 0).unwrap().value, "b");
    }

    #[test]
    fn entries_no_recording_used_go_after_their_age() {
        let mut s = shard(4);
        s.store(1, 0, "a", 10);
        s.store(2, 0, "b", 10);
        assert!(s.look(&1, 10 + AGE - 1).is_some());
        assert_eq!(s.len(), 2);
        // At 10 + AGE, 2 (used last at 10) goes; 1 stays.
        assert!(s.look(&2, 10 + AGE).is_none());
        assert!(s.look(&1, 10 + AGE).is_some());
        assert_eq!(s.len(), 1);
        assert_eq!(s.take_gone(), (vec!["b"], [1, 0]));
    }

    #[test]
    fn room_is_made_by_letting_one_entry_go_the_one_used_longest_ago() {
        let mut s = shard(3);
        let a = s.store(1, 0, "a", 5).unwrap();
        s.store(2, 0, "b", 5);
        s.store(3, 0, "c", 5);
        // 2 and 3 used later than 1.
        assert!(s.look(&2, 6).is_some());
        assert!(s.look(&3, 6).is_some());
        // Full: 1 goes, nothing else.
        assert_eq!(s.store(4, 0, "d", 6), Some(a));
        assert_eq!(s.len(), 3);
        assert!(s.look(&1, 6).is_none());
        assert!(s.look(&2, 6).is_some() && s.look(&3, 6).is_some() && s.look(&4, 6).is_some());
        assert_eq!(s.take_gone(), (vec!["a"], [0, 1]));
        // Even when every entry was used in this frame, one goes, not all.
        assert!(s.store(5, 0, "e", 6).is_some());
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn places_stay_within_the_most() {
        let mut s = shard(5);
        let mut seen = std::collections::BTreeSet::new();
        for frame in 0..60u64 {
            for key in 0..9u32 {
                let k = key + (frame as u32 % 3) * 4;
                if s.look(&k, frame).is_none() {
                    let at = s.store(k, 0, "x", frame).unwrap();
                    assert!(at < 5);
                    seen.insert(at);
                }
                assert!(s.len() <= 5);
            }
        }
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn a_shard_of_no_places_keeps_nothing() {
        let mut s = shard(0);
        assert_eq!(s.store(1, 0, "a", 0), None);
        assert!(s.look(&1, 0).is_none());
    }

    #[test]
    fn clearing_lets_every_entry_go() {
        let mut s = shard(4);
        s.store(1, 0, "a", 0);
        s.store(2, 0, "b", 0);
        s.clear();
        assert_eq!(s.len(), 0);
        let (mut gone, _) = s.take_gone();
        gone.sort_unstable();
        assert_eq!(gone, ["a", "b"]);
        assert!(s.store(3, 0, "c", 0).unwrap() < 2);
    }

    #[test]
    fn records_spread_over_the_shards() {
        let mut counts = [0u32; SHARDS];
        // Entries 0.. at generation 1, and placed views' records 256 bytes
        // apart: each shard gets about its share.
        for i in 0..8192u32 {
            counts[shard_of(&[0x4549_5676, i, 1])] += 1;
        }
        for i in 0..8192u64 {
            let address = 0x2_0000_0000 + i * 256;
            counts[shard_of(&[0x4549_5676, address as u32, (2 << 30) | (address >> 32) as u32])] += 1;
        }
        let share = 2 * 8192 / SHARDS as u32;
        assert!(counts.iter().all(|&n| n > share / 2 && n < share * 2), "{counts:?}");
    }

    /// A model of the tables and of buffer views made on their copies, as
    /// `stamped`'s model, with views kept for three threads that each look,
    /// check, make and keep in steps that interleave: a look copies an
    /// entry (and its serial and stamp) under the lock, the stamp is
    /// checked after it, and a renewal or a letting go names the serial.
    /// The tables change at random between any two steps. Every view a
    /// thread copies must be the one a make would give at its check.
    #[test]
    fn a_view_copied_by_any_thread_is_the_one_made_now() {
        use super::super::stamped::{Held, copies_hold};
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        const RECORDS: usize = 12;
        let mut copy: Vec<u64> = (0..RECORDS as u64).collect();
        let mut next = RECORDS as u64;
        let mut count = 0u64;
        let view = |record: usize, copy: u64| copy * 64 + record as u64;
        // (The count when the copies were found, the copies.)
        let mut s: Shard<usize, (u64, (u64, u64)), u64, Plain> = Shard::new(9);
        enum Step {
            Idle,
            Looked { record: usize, serial: u64, stamp: (u64, (u64, u64)), value: u64 },
            Counted { record: usize, before: u64 },
            Made { record: usize, before: u64, on: u64, value: u64 },
        }
        let mut threads = [Step::Idle, Step::Idle, Step::Idle];
        let (mut copied, mut made) = (0, 0);
        for n in 0..300_000u64 {
            let frame = n / 60;
            if random().is_multiple_of(5) {
                count += 1;
                let r = random();
                if !r.is_multiple_of(3) {
                    copy[(r >> 8) as usize % RECORDS] = next;
                    next += 1;
                }
            }
            let t = (random() >> 20) as usize % threads.len();
            threads[t] = match std::mem::replace(&mut threads[t], Step::Idle) {
                Step::Idle => {
                    let record = (random() >> 16) as usize % RECORDS;
                    match s.look(&record, frame) {
                        Some(found) => Step::Looked { record, serial: found.serial, stamp: *found.stamp, value: *found.value },
                        None => Step::Counted { record, before: count },
                    }
                }
                Step::Looked { record, serial, stamp, value } => {
                    let found = copy[record];
                    let (held, kept) = copies_hold(stamp.0, count, stamp.1, || Some((found, found)));
                    if held == Held::BufferMoved {
                        s.let_go(&record, serial);
                        Step::Counted { record, before: count }
                    } else {
                        assert_eq!(value, view(record, copy[record]), "step {n}");
                        copied += 1;
                        if held == Held::Renewed {
                            s.renew(&record, serial, (kept, stamp.1));
                        }
                        Step::Idle
                    }
                }
                Step::Counted { record, before } => {
                    let on = copy[record];
                    Step::Made { record, before, on, value: view(record, on) }
                }
                Step::Made { record, before, on, value } => {
                    assert!(s.store(record, (before, (on, on)), value, frame).is_some_and(|at| at < 9));
                    made += 1;
                    Step::Idle
                }
            };
        }
        assert!(copied > made, "{copied} copied, {made} made");
    }
}
