//! A thread's views of lists' tables kept from one recording to the next,
//! each with a stamp of what it was made from (`VICTORY_VIEW_STAMPS`,
//! `super::view_stamps`). Which entry a record finds, when one is dropped,
//! and where its slots are. Pure: its tests run anywhere.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash};

/// Why [`Cache::look`] found no view to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Missed {
    /// One was kept, and what it was made from changed: it is dropped.
    Moved,
    /// None was kept (or none since one was dropped for a stamp that moved).
    Missing,
    /// One was kept, and was dropped for room or because no recording used
    /// it for [`AGE`] frames.
    Evicted,
}

/// Frames an entry no recording used stays.
pub(crate) const AGE: u64 = 2;

struct Entry<S, V> {
    /// Its place: slots `2 * at` (the view) and `2 * at + 1` (its raw twin).
    at: u32,
    stamp: S,
    value: V,
    /// The frame a recording used it last.
    used: u64,
}

/// Views by record (`K`), each with its stamp (`S`) and what the caller
/// keeps beside it (`V`: whether it has a twin, the resource it holds), in
/// at most `most` places.
pub(crate) struct Cache<K, S, V, H> {
    entries: HashMap<K, Entry<S, V>, H>,
    /// Places given back.
    free: Vec<u32>,
    /// Places never given out are those from here on.
    next: u32,
    most: u32,
    /// Records whose entry was dropped for room or age (cleared when they
    /// are many: then such a record counts as [`Missed::Missing`]).
    evicted: HashSet<K, H>,
    /// The frame entries were last aged at.
    frame: u64,
}

impl<K: Hash + Eq + Clone, S, V, H: BuildHasher + Default> Cache<K, S, V, H> {
    pub(crate) fn new(most: u32) -> Self {
        Cache {
            entries: HashMap::default(),
            free: Vec::new(),
            next: 0,
            most,
            evicted: HashSet::default(),
            frame: 0,
        }
    }

    /// Entries kept.
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The entry of `key` and its place, if it is kept and `holds` says its
    /// stamp still holds (`holds` may renew the stamp); entries of a frame
    /// [`AGE`] or more before `frame` are dropped first. A stamp that does
    /// not hold drops its entry.
    pub(crate) fn look(&mut self, key: &K, frame: u64, holds: impl FnOnce(&mut S) -> bool) -> Result<(u32, &V), Missed> {
        self.age(frame);
        let held = self.entries.get_mut(key).map(|entry| {
            let held = holds(&mut entry.stamp);
            if held {
                entry.used = frame;
            }
            held
        });
        match held {
            Some(true) => {
                let entry = &self.entries[key];
                Ok((entry.at, &entry.value))
            }
            Some(false) => {
                if let Some(entry) = self.entries.remove(key) {
                    self.free.push(entry.at);
                }
                Err(Missed::Moved)
            }
            None if self.evicted.remove(key) => Err(Missed::Evicted),
            None => Err(Missed::Missing),
        }
    }

    /// Keeps `value` made from what `stamp` says for `key`; its place, or
    /// `None` if every place is taken by an entry used in `frame`. Room is
    /// made by dropping every entry not used in `frame`.
    pub(crate) fn store(&mut self, key: K, stamp: S, value: V, frame: u64) -> Option<u32> {
        if let Some(entry) = self.entries.remove(&key) {
            self.free.push(entry.at);
        }
        if self.free.is_empty() && self.next >= self.most {
            self.drop_where(|used| used < frame);
        }
        let at = match self.free.pop() {
            Some(at) => at,
            None if self.next < self.most => {
                self.next += 1;
                self.next - 1
            }
            None => return None,
        };
        self.entries.insert(key, Entry { at, stamp, value, used: frame });
        Some(at)
    }

    /// Drops the entries no recording used for [`AGE`] frames before
    /// `frame`, once a frame.
    fn age(&mut self, frame: u64) {
        if frame == self.frame {
            return;
        }
        self.frame = frame;
        self.drop_where(|used| used.saturating_add(AGE) <= frame);
    }

    fn drop_where(&mut self, old: impl Fn(u64) -> bool) {
        if self.evicted.len() > 4 * self.most as usize {
            self.evicted.clear();
        }
        let (free, evicted) = (&mut self.free, &mut self.evicted);
        self.entries.retain(|key, entry| {
            if !old(entry.used) {
                return true;
            }
            free.push(entry.at);
            evicted.insert(key.clone());
            false
        });
    }
}

/// What the look at a kept view's stamp found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// The same stamp.
    Same,
    /// A buffer view whose tables moved, found on the same copies again.
    Renewed,
    /// A buffer view now found on other copies.
    BufferMoved,
    /// A texture view whose host copy or first level shown changed.
    TextureMoved,
}

/// Whether a buffer view made on the copies `copies` (their ids) while the
/// count of the tables they are found in was `moved` is made on the same
/// ones now that it is `now`: it is if the count is the same (no table
/// changed since), or if `find` finds the same copies again; and the count
/// to keep with it (`now` once found again: it was read before `find`
/// looked).
pub(crate) fn copies_hold(moved: u64, now: u64, copies: (u64, u64), find: impl FnOnce() -> Option<(u64, u64)>) -> (Held, u64) {
    if now == moved {
        return (Held::Same, moved);
    }
    if find() == Some(copies) {
        (Held::Renewed, now)
    } else {
        (Held::BufferMoved, moved)
    }
}

/// Which of the frame line's counters a look counts in: copied (stamp the
/// same, or renewed), made for a buffer view's copies changed, for a
/// texture's, none kept, the one kept let go.
#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn counted(looked: Result<(), Missed>, held: Held) -> usize {
    match (looked, held) {
        (Ok(()), Held::Same) => 0,
        (Ok(()), _) => 1,
        (Err(Missed::Moved), Held::TextureMoved) => 3,
        (Err(Missed::Moved), _) => 2,
        (Err(Missed::Missing), _) => 4,
        (Err(Missed::Evicted), _) => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::{AGE, Cache, Held, Missed, copies_hold, counted};

    type Plain = std::collections::hash_map::RandomState;

    /// A stamp, and what is kept beside it.
    fn cache(most: u32) -> Cache<u32, u64, &'static str, Plain> {
        Cache::new(most)
    }

    #[test]
    fn a_view_is_found_while_its_stamp_holds() {
        let mut c = cache(4);
        assert_eq!(c.look(&1, 0, |_| true).err(), Some(Missed::Missing));
        let at = c.store(1, 7, "a", 0).unwrap();
        assert_eq!(c.look(&1, 0, |&mut s| s == 7).ok(), Some((at, &"a")));
        assert_eq!(c.look(&1, 1, |&mut s| s == 7).ok(), Some((at, &"a")));
        // The stamp moved: dropped, and not found again.
        assert_eq!(c.look(&1, 1, |&mut s| s == 8).err(), Some(Missed::Moved));
        assert_eq!(c.look(&1, 1, |_| true).err(), Some(Missed::Missing));
        assert_eq!(c.len(), 0);
        // Its place is given out again.
        assert_eq!(c.store(2, 1, "b", 1), Some(at));
    }

    #[test]
    fn a_renewed_stamp_is_kept() {
        let mut c = cache(4);
        c.store(1, 7, "a", 0);
        assert!(
            c.look(&1, 0, |s| {
                *s = 9;
                true
            })
            .is_ok()
        );
        assert!(c.look(&1, 0, |&mut s| s == 9).is_ok());
        assert_eq!(c.look(&1, 0, |&mut s| s == 7).err(), Some(Missed::Moved));
    }

    #[test]
    fn entries_no_recording_used_go_after_their_age() {
        let mut c = cache(4);
        c.store(1, 0, "a", 10);
        c.store(2, 0, "b", 10);
        // Both stay through frame 10 + AGE - 1; 1 is used then.
        assert!(c.look(&1, 10 + AGE - 1, |_| true).is_ok());
        assert_eq!(c.len(), 2);
        // At 10 + AGE, 2 (used last at 10) goes; 1 stays.
        assert_eq!(c.look(&2, 10 + AGE, |_| true).err(), Some(Missed::Evicted));
        assert_eq!(c.len(), 1);
        assert!(c.look(&1, 10 + AGE, |_| true).is_ok());
        // Said once: after that it is missing.
        assert_eq!(c.look(&2, 10 + AGE, |_| true).err(), Some(Missed::Missing));
    }

    #[test]
    fn room_is_made_from_entries_of_earlier_frames_only() {
        let mut c = cache(2);
        let a = c.store(1, 0, "a", 0).unwrap();
        let b = c.store(2, 0, "b", 1).unwrap();
        assert_ne!(a, b);
        // Full, and both used in frame 1: no room.
        assert!(c.look(&1, 1, |_| true).is_ok());
        assert_eq!(c.store(3, 0, "c", 1), None);
        assert_eq!(c.len(), 2);
        // In frame 2 both are of an earlier frame: dropped for the new one.
        let at = c.store(3, 0, "c", 2).unwrap();
        assert!(at == a || at == b);
        assert_eq!(c.len(), 1);
        assert_eq!(c.look(&1, 2, |_| true).err(), Some(Missed::Evicted));
        assert_eq!(c.look(&2, 2, |_| true).err(), Some(Missed::Evicted));
        assert!(c.look(&3, 2, |_| true).is_ok());
    }

    #[test]
    fn places_stay_within_the_most() {
        let mut c = cache(3);
        let mut seen = std::collections::BTreeSet::new();
        for frame in 0..50u64 {
            for key in 0..5u32 {
                let k = key + (frame as u32 % 4) * 5;
                if c.look(&k, frame, |&mut s| s == frame / 3).is_err()
                    && let Some(at) = c.store(k, frame / 3, "x", frame)
                {
                    assert!(at < 3);
                    seen.insert(at);
                }
                assert!(c.len() <= 3);
            }
        }
        assert_eq!(seen.len(), 3);
    }

    #[test]
    fn a_record_stored_again_keeps_one_place() {
        let mut c = cache(2);
        c.store(1, 0, "a", 0);
        c.store(1, 1, "b", 0);
        assert_eq!(c.len(), 1);
        assert_eq!(c.look(&1, 0, |&mut s| s == 1).ok().map(|(_, v)| *v), Some("b"));
        assert!(c.store(2, 0, "c", 0).is_some());
        assert_eq!(c.store(3, 0, "d", 0), None);
    }

    #[test]
    fn copies_are_looked_up_again_only_when_the_tables_moved() {
        let mut looked = false;
        assert_eq!(copies_hold(5, 5, (1, 2), || {
            looked = true;
            None
        }), (Held::Same, 5));
        assert!(!looked);
        assert_eq!(copies_hold(5, 7, (1, 2), || Some((1, 2))), (Held::Renewed, 7));
        assert_eq!(copies_hold(5, 7, (1, 2), || Some((1, 3))), (Held::BufferMoved, 5));
        assert_eq!(copies_hold(5, 7, (1, 2), || None), (Held::BufferMoved, 5));
    }

    #[test]
    fn looks_are_counted_by_cause() {
        assert_eq!(counted(Ok(()), Held::Same), 0);
        assert_eq!(counted(Ok(()), Held::Renewed), 1);
        assert_eq!(counted(Err(Missed::Moved), Held::BufferMoved), 2);
        assert_eq!(counted(Err(Missed::Moved), Held::TextureMoved), 3);
        assert_eq!(counted(Err(Missed::Missing), Held::Same), 4);
        assert_eq!(counted(Err(Missed::Evicted), Held::Same), 5);
    }

    /// A model of the tables and of buffer views made on their copies: each
    /// record's range is found on a copy (an id no other copy has had); a
    /// change gives a range another copy, or moves the count only (another
    /// range's change), and lands at random before a look, between the
    /// count read for a make and its lookup, or between its lookup and its
    /// keeping. Every view copied must be the one made now.
    #[test]
    fn a_view_copied_is_the_one_made_now() {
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
        // (The view: its record and its copy.)
        let view = |record: usize, copy: u64| copy * 64 + record as u64;
        let mut c: Cache<usize, (u64, (u64, u64)), u64, Plain> = Cache::new(8);
        let (mut copied, mut made) = (0, 0);
        for step in 0..200_000u64 {
            let frame = step / 50;
            let mut change = |count: &mut u64, copy: &mut Vec<u64>, random: u64| {
                *count += 1;
                if !random.is_multiple_of(3) {
                    copy[(random >> 8) as usize % RECORDS] = next;
                    next += 1;
                }
            };
            if random().is_multiple_of(7) {
                change(&mut count, &mut copy, random());
            }
            let record = (random() >> 16) as usize % RECORDS;
            let now = count;
            let found = copy[record];
            let looked = c
                .look(&record, frame, |stamp| {
                    let (held, kept) = copies_hold(stamp.0, now, stamp.1, || Some((found, found)));
                    stamp.0 = kept;
                    held != Held::BufferMoved
                })
                .map(|(_, v)| *v);
            match looked {
                Ok(v) => {
                    assert_eq!(v, view(record, copy[record]), "step {step}");
                    copied += 1;
                }
                Err(_) => {
                    // Made: the count first, the lookup and the view after.
                    let before = count;
                    if random().is_multiple_of(5) {
                        change(&mut count, &mut copy, random());
                    }
                    let on = copy[record];
                    let v = view(record, on);
                    if random().is_multiple_of(5) {
                        change(&mut count, &mut copy, random());
                    }
                    c.store(record, (before, (on, on)), v, frame);
                    made += 1;
                }
            }
        }
        assert!(copied > made, "{copied} copied, {made} made");
    }
}
