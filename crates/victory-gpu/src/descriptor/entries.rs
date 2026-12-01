//! The table's entries read without its lock (`VICTORY_ENTRIES_LOCAL`,
//! `super::entries_local`): each entry's generation now, kept where any
//! thread reads it with one atomic load ([`Generations`]), and per thread a
//! copy of the views it read ([`Local`]), each under the generation it was
//! read at. Pure: its tests run anywhere.
//!
//! Every view of a resource object a draw reads is found by its record's
//! entry and generation (`super::view_at`), under the read lock of the one
//! table of views (`super::VIEWS`): on five recording threads at once, each
//! read an atomic change of the lock's word, which every one of them
//! writes. Entries change rarely (a view not seen before, a resource
//! released), so the view of an entry at a generation is read once by a
//! thread under the lock and from its copy after that, while the
//! generation is still the entry's.
//!
//! Why a copy is exact: the view of entry `i` at generation `g` never
//! changes. An entry's view is written only when the entry is made (at
//! generation 1, before any record names it) and when a freed entry is
//! given out again, and an entry is freed only by `super::forget`, which
//! moves its generation first: the next view of that entry is under
//! another generation. So a view read while `g` was the entry's is the
//! view of `(i, g)` for good; what a copy must know is only whether `g` is
//! still the entry's, which [`Generations`] says. Both writers of a
//! generation (`super::words_for`, `super::forget`) store it there under the
//! table's writer's lock, after they changed the table. A reader that loads
//! the old generation is ordered as a reader that took the read lock
//! before the writer did: as before, the view it returns may be of a
//! resource being released, which the title must not do while it records
//! lists that read it.

use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

/// Entries a chunk of [`Generations`] holds.
const CHUNK_BITS: u32 = 12;
const CHUNK: usize = 1 << CHUNK_BITS;
/// Chunks: entries past `CHUNKS * CHUNK` (16 million) are read under the
/// lock, as before.
const CHUNKS: usize = 1 << 12;

/// Each entry's generation, readable without a lock: chunks of atomics
/// made the first time an entry in them is given one, and never freed (an
/// entry is never taken out of the table, only freed for reuse). 0: no
/// generation known (generations are 1 or more).
pub(crate) struct Generations {
    chunks: [AtomicPtr<AtomicU32>; CHUNKS],
}

impl Generations {
    pub(crate) const fn new() -> Generations {
        Generations {
            chunks: [const { AtomicPtr::new(std::ptr::null_mut()) }; CHUNKS],
        }
    }

    /// Entry `i`'s generation is now `generation`. Called under the
    /// table's writer's lock, after the table holds it.
    pub(crate) fn set(&self, i: u32, generation: u32) {
        let Some(chunk) = self.chunks.get((i >> CHUNK_BITS) as usize) else {
            return;
        };
        let mut at = chunk.load(Ordering::Acquire);
        if at.is_null() {
            let made: &'static [AtomicU32] = Box::leak((0..CHUNK).map(|_| AtomicU32::new(0)).collect::<Box<[_]>>());
            let made = made.as_ptr().cast_mut();
            // (One writer at a time; if another made it, its chunk is the
            // one, and this one is never used.)
            at = match chunk.compare_exchange(std::ptr::null_mut(), made, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => made,
                Err(theirs) => theirs,
            };
        }
        // SAFETY: a chunk of `CHUNK` atomics, never freed.
        unsafe { &*at.add(i as usize & (CHUNK - 1)) }.store(generation, Ordering::Release);
    }

    /// Entry `i`'s generation now, if one was given.
    pub(crate) fn get(&self, i: u32) -> Option<u32> {
        let at = self.chunks.get((i >> CHUNK_BITS) as usize)?.load(Ordering::Acquire);
        if at.is_null() {
            return None;
        }
        // SAFETY: as in `set`.
        let generation = unsafe { &*at.add(i as usize & (CHUNK - 1)) }.load(Ordering::Acquire);
        (generation != 0).then_some(generation)
    }
}

/// Places in a thread's [`Local`]: entry `i` goes at `i % LOCAL`. Entries
/// are numbered from 0 up and freed ones given out again, so the entries in
/// use are about the first ones: up to `LOCAL` of them, none shares a place.
/// About 1 MiB a thread that reads entries with the switch on.
pub(crate) const LOCAL: usize = 8192;

/// A thread's copy of views it read: per place the entry, the generation
/// it was read at, and its view.
pub(crate) struct Local<V> {
    places: Vec<Option<(u32, u32, V)>>,
}

impl<V: Clone> Local<V> {
    pub(crate) fn new() -> Local<V> {
        Local {
            places: (0..LOCAL).map(|_| None).collect(),
        }
    }

    /// The view of entry `i` at `generation`, if this thread read it and
    /// `generation` is the entry's now (`now`, from [`Generations::get`]).
    fn get(&self, i: u32, generation: u32, now: Option<u32>) -> Option<&V> {
        if now != Some(generation) {
            return None;
        }
        match &self.places[i as usize % LOCAL] {
            Some((at, read, view)) if *at == i && *read == generation => Some(view),
            _ => None,
        }
    }

    fn put(&mut self, i: u32, generation: u32, view: V) {
        self.places[i as usize % LOCAL] = Some((i, generation, view));
    }
}

/// How [`read`] found a view (for the frame line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// From the thread's copy: no lock.
    Local = 0,
    /// Under the lock, and copied.
    Filled = 1,
    /// Under the lock alone: no view (the generation is not the entry's),
    /// or the generation moved while it was read.
    Locked = 2,
}

/// The view of entry `i` at `generation`: from `local` while `generations`
/// says the generation is the entry's, else as `locked` reads it under the
/// table's lock (kept in `local` if the generation was the entry's before
/// that read: a view read then is the one of `(i, generation)` whatever
/// happened since, see the module's comment).
pub(crate) fn read<V: Clone>(
    local: &mut Local<V>,
    generations: &Generations,
    i: u32,
    generation: u32,
    locked: impl FnOnce() -> Option<V>,
) -> (Option<V>, Read) {
    let now = generations.get(i);
    if let Some(view) = local.get(i, generation, now) {
        return (Some(view.clone()), Read::Local);
    }
    let view = locked();
    match &view {
        Some(read) if now == Some(generation) => {
            local.put(i, generation, read.clone());
            (view, Read::Filled)
        }
        _ => (view, Read::Locked),
    }
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, CHUNKS, Generations, LOCAL, Local, Read, read};

    #[test]
    fn generations_are_read_as_they_were_set() {
        let g = Box::new(Generations::new());
        assert_eq!(g.get(0), None);
        g.set(0, 1);
        g.set(CHUNK as u32 - 1, 7);
        g.set(CHUNK as u32, 9);
        assert_eq!(g.get(0), Some(1));
        assert_eq!(g.get(CHUNK as u32 - 1), Some(7));
        assert_eq!(g.get(CHUNK as u32), Some(9));
        // Not given yet, in a chunk that is made and in one that is not.
        assert_eq!(g.get(1), None);
        assert_eq!(g.get(5 * CHUNK as u32), None);
        g.set(0, 2);
        assert_eq!(g.get(0), Some(2));
        // Past the chunks: never known (read under the lock).
        let past = (CHUNKS * CHUNK) as u32;
        g.set(past, 3);
        assert_eq!(g.get(past), None);
    }

    #[test]
    fn a_copy_stands_only_at_the_entrys_generation() {
        let g = Generations::new();
        let mut local: Local<&str> = Local::new();
        g.set(3, 1);
        assert_eq!(read(&mut local, &g, 3, 1, || Some("a")), (Some("a"), Read::Filled));
        assert_eq!(read(&mut local, &g, 3, 1, || panic!("read from the copy")), (Some("a"), Read::Local));
        // The entry freed (its generation moved): the copy is not used, and
        // the stale record finds nothing under the lock.
        g.set(3, 2);
        assert_eq!(read(&mut local, &g, 3, 1, || None), (None, Read::Locked));
        // The entry given out again: its new view is read and copied.
        assert_eq!(read(&mut local, &g, 3, 2, || Some("b")), (Some("b"), Read::Filled));
        assert_eq!(read(&mut local, &g, 3, 2, || panic!("read from the copy")), (Some("b"), Read::Local));
        // An entry sharing the place takes it over.
        let other = 3 + LOCAL as u32;
        g.set(other, 1);
        assert_eq!(read(&mut local, &g, other, 1, || Some("c")), (Some("c"), Read::Filled));
        assert_eq!(read(&mut local, &g, 3, 2, || Some("b")), (Some("b"), Read::Filled));
    }

    #[test]
    fn a_view_read_as_the_generation_moves_is_not_copied() {
        let g = Generations::new();
        let mut local: Local<&str> = Local::new();
        g.set(1, 4);
        // Not known before the read: not copied.
        assert_eq!(read(&mut local, &g, 2, 1, || Some("x")), (Some("x"), Read::Locked));
        // The generation the record names is not the entry's: not copied
        // (the lock's read says what it says).
        assert_eq!(read(&mut local, &g, 1, 3, || None), (None, Read::Locked));
        assert_eq!(read(&mut local, &g, 1, 4, || Some("y")), (Some("y"), Read::Filled));
    }

    /// A model of the table ([`Table`]): entries made, freed (generation
    /// moved) and given out again with another view, as `words_for` and
    /// `forget` do, each change stored in the generations under the "lock".
    /// Records of every entry and generation ever given are read on three
    /// threads' copies, and some reads have a change land between their load
    /// of the generation and their read under the lock. Every read gives
    /// what the table gives under its lock before or after that change, and
    /// a read with nothing in between gives what it gives now.
    #[test]
    fn copies_read_what_the_table_holds() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut table = Table::new();
        let generations = Generations::new();
        let mut threads: Vec<Local<u64>> = (0..3).map(|_| Local::new()).collect();
        let (mut local, mut filled) = (0, 0);
        for _ in 0..200_000 {
            let r = random();
            if r.is_multiple_of(50) || table.records.is_empty() {
                table.change(&generations, random());
                continue;
            }
            let (i, generation) = table.records[(r >> 8) as usize % table.records.len()];
            let thread = &mut threads[(r >> 40) as usize % 3];
            let before = table.view_at(i, generation);
            let between = (r >> 20).is_multiple_of(97);
            let change = random();
            let mut after = before;
            let (view, how) = read(thread, &generations, i, generation, || {
                if between {
                    table.change(&generations, change);
                }
                after = table.view_at(i, generation);
                after
            });
            if between {
                assert!(view == before || view == after, "{i} {generation}: {view:?}, {before:?} / {after:?}");
            } else {
                assert_eq!(view, before, "{i} {generation}");
            }
            // Nothing in between now: what the table says.
            let (again, _) = read(thread, &generations, i, generation, || table.view_at(i, generation));
            assert_eq!(again, table.view_at(i, generation), "{i} {generation} again");
            match how {
                Read::Local => local += 1,
                Read::Filled => filled += 1,
                Read::Locked => {}
            }
        }
        assert!(local > filled, "{local} from copies, {filled} copied");
    }

    /// The table of [`copies_read_what_the_table_holds`] (its generations
    /// apart: readers load them while it changes).
    struct Table {
        /// Per entry: its view, its generation, and whether it is free.
        list: Vec<(u64, u32, bool)>,
        free: Vec<u32>,
        views: u64,
        /// Every (entry, generation) a record was given.
        records: Vec<(u32, u32)>,
    }

    impl Table {
        fn new() -> Table {
            Table {
                list: Vec::new(),
                free: Vec::new(),
                views: 0,
                records: Vec::new(),
            }
        }

        fn view_at(&self, i: u32, generation: u32) -> Option<u64> {
            self.list
                .get(i as usize)
                .and_then(|&(view, now, _)| (now == generation).then_some(view))
        }

        /// `forget` of an entry (a third of the time), else `words_for` of
        /// a view not seen before.
        fn change(&mut self, generations: &Generations, r: u64) {
            if r.is_multiple_of(3) && !self.list.is_empty() {
                let i = (r >> 8) as usize % self.list.len();
                let entry = &mut self.list[i];
                if !entry.2 {
                    entry.1 += 1;
                    entry.2 = true;
                    generations.set(i as u32, entry.1);
                    self.free.push(i as u32);
                }
                return;
            }
            self.views += 1;
            let i = match self.free.pop() {
                Some(i) => {
                    self.list[i as usize].0 = self.views;
                    self.list[i as usize].2 = false;
                    i
                }
                None => {
                    self.list.push((self.views, 1, false));
                    self.list.len() as u32 - 1
                }
            };
            let generation = self.list[i as usize].1;
            generations.set(i, generation);
            self.records.push((i, generation));
        }
    }
}
