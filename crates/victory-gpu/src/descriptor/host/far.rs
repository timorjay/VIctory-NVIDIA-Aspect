//! Tables that reach past the host heap's end, kept across draws, lists and
//! frames (`VICTORY_FAR_TABLES=1`; off by default; with `VICTORY_AB` naming it,
//! on and off while the title runs; [`on`]).
//!
//! A host view heap holds 1,000,000 views on NVIDIA, and the title's heap goes
//! past 1.2 million slots: the first 500,000 are kept in place, the rest of
//! the host heap is dynamic slots (`VICTORY_DYNAMIC_SLOTS`). A table that
//! reaches past the slots kept in place was made afresh in dynamic slots for
//! every list that bound it (`crate::draw::State::tables`): in the test spot
//! (2 Dec) 12,500 of the 23,500 tables bound a frame, spread over the title
//! slots from 393,216 to past 1,179,648, and their binds were the frame's slow
//! list calls. Of 25.8 ms a frame in list calls of 50 us or more on the
//! title's five recording threads, the bind was 22.4 ms and its tables 15.2 ms
//! (153 made afresh in them), of which views listed 4.2 ms, views made by the
//! driver 3.4 ms and made readable 3.5 ms.
//!
//! Here such a table, once made, stays in slots of the host heap kept for it
//! ([`slots`], taken once from the dynamic ones, `VICTORY_FAR_TABLES_SLOTS`),
//! found again by the records it holds, and is bound from there by any list
//! while each of its slots is what a table made afresh now would hold.
//!
//! Copies are found by the table's shape: its length and its records, those
//! of constant buffer views counted only as such ([`shape_of`]). A copy whose
//! records are all the table's is bound as it is (by as many lists at once as
//! bind it); one that differs only in constant buffer views and that no
//! unfinished list holds has those slots made again from the table's records
//! and is bound then ([`Shard::rewrite`]); else the table is made into new
//! slots, and a shape keeps up to [`CHAIN`] copies. The title's draws bind
//! their constants at addresses that move from frame to frame (9,700 of the
//! 10,600 constant buffer views a frame in tables made afresh lie on 16 bytes
//! only, a ring's), beside views that stay: keyed by every record, such a
//! table would be another every frame.
//!
//! Why a table bound from here is the one a make would make now, slot by slot:
//! - **Its records.** The records of all its slots are read from the title's
//!   memory at the bind and compared word for word with those the copy was
//!   made from (the shape's hash only finds the copies to compare with); a
//!   slot whose record differs is made again from the record now, else the
//!   copy is not bound. However the title wrote them (a view made at the
//!   slot, a copy of descriptors, records copied as bytes, which
//!   `VICTORY_HEAP_SYNC` may or may not be looking for), the bind sees what
//!   is there now; nothing that watches the heap's pages is relied on, as such
//!   passes run once a frame and may come after the draw. The table's place
//!   in the title's heap is not part of the key: a table past the end has no
//!   title slot of its own on the host (no texture queue or heap pass entry is
//!   noted for it, `title_first` is none), so its host slots are made from its
//!   records alone. The title writes its draws' tables anew every frame (some
//!   16,000 records a frame copied in as bytes in the test spot), often the
//!   same records at another place.
//! - **The view a record names.** A constant buffer view and a view of placed
//!   memory are named whole by the words; a table entry names the view the
//!   entry had at the record's generation, which never changes, and once the
//!   title releases the resource the generation moves and the record names no
//!   view (`descriptor::entries`). That is checked without the table's lock
//!   (`ENTRY_GENERATIONS`); a record that named no view names none later.
//! - **What else the host descriptor is made from.** Every input of the make
//!   that can change while the title runs is in the view's [`Stamp`], the one
//!   `VICTORY_VIEWS_SHARED` keeps views with (`super::views_shared` says why
//!   it is all): for a buffer view the copy found for its range and the one it
//!   is made on, by id, while `crate::shadow::views_moved` holds; for a texture
//!   view the host copy's serial (a copy let go, grown, evicted or made again
//!   is another) and the count of changes of the first level shown. A constant
//!   buffer view (only with `VICTORY_CBV_IN_PLACE`) is made as a title slot
//!   kept in place makes it, a raw view of its bytes on their host copy
//!   (`super::cbv::make`), and stamped as a buffer view with the copies that
//!   make found and made it on. A slot whose stamp no longer holds is made
//!   again in place when no unfinished list holds the table, and the table is
//!   made afresh elsewhere when one does.
//! - **What has no stamp.** A view whose make found no stamp to keep (a texture
//!   without a host copy before the make, a buffer view made on its buffer's
//!   copy where one of its own bytes may come later, a make that failed, any
//!   texture view with `VICTORY_SHOW_MAPPED=1`, a view of placed memory whose
//!   shape this thread cannot read): its table is bound by the list that made
//!   it, as before, and let go once that list has run.
//! - **What the draw reads.** The bind still brings up to date everything the
//!   draw reads through the table (`crate::draw::readable`), as for a table
//!   made in the list: buffer copies refreshed at submission, textures
//!   uploaded, writes noted; and constant buffer views refreshed as a table
//!   kept in place with `VICTORY_CBV_IN_PLACE` has them, every one of the
//!   table's (a table made afresh copied every one of them per list).
//! - **Who reads the slots.** A copy's slots are written again (made again in
//!   place, or let go for another) only while no list that bound it is
//!   unfinished: each bind counts the list in, and the list counts itself out
//!   where it gives back its dynamic slots (`State::tables_done`, or its drop),
//!   once its submission has run.
//!
//! Left to be made as before (counted on the frame line): tables made afresh
//! for a 16-bit view shown converted, or for constants of their own (constant
//! buffer views without `VICTORY_CBV_IN_PLACE`, picked by an index the program
//! computes, or with `VICTORY_PLACED_SNAPSHOT`, `VICTORY_PLACED_SHARED` or
//! `VICTORY_DIRECT_CONSTANTS`, which copy them per list); heaps with raw twins
//! (no table reaches past those); tables longer than a quarter of a part's
//! slots; tables for which no room is left that no unfinished list holds, or
//! whose shape has [`CHAIN`] copies that unfinished lists hold.
//!
//! What changes for a table's constant buffer views: each list had a copy of
//! their bytes of its own, filled at its submission; now they are shown on the
//! title memory's host copy, brought up to date by the list at its submission,
//! as `VICTORY_CBV_IN_PLACE` already shows those of the 3,600 tables a frame it
//! keeps in place.
//!
//! What it holds: [`slots`] slots of the host heap (131,072 by default, out of
//! the dynamic ones), and per slot the record it was made from and its stamp
//! (some 44 bytes: 5.8 MB for 131,072). A copy's slots hold the host resources
//! they view, as any slot does; a copy no list bound for [`AGE`] frames is let
//! go and its slots made null, which lets those go.

use std::collections::HashMap;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
use std::sync::{Mutex, OnceLock};

use super::stamped::Held;
use super::{HostHeap, MADE_ON, NOT_EXACT, Stamp, make_twinned, null_for, stamp_before, stamp_holds, texture_stamp};
use crate::descriptor::{ENTRY_GENERATIONS, KIND_SHIFT, PLACED, VIEW_TAG, View, view_at};

/// Whether tables reaching past the host heap's end are kept
/// (`VICTORY_FAR_TABLES=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs: off, every such table is made as before, and
/// what is kept stays for when it is on again).
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_FAR_TABLES")
}

/// The slots kept for far tables (`VICTORY_FAR_TABLES_SLOTS`, read once;
/// [`DEFAULT_SLOTS`] unless set), taken from the dynamic slots the first
/// time a far table is bound with the switch on: at most half of those, in
/// [`SHARDS`] equal parts of a multiple of 64.
fn slots() -> u32 {
    static SLOTS: OnceLock<u32> = OnceLock::new();
    *SLOTS.get_or_init(|| {
        std::env::var("VICTORY_FAR_TABLES_SLOTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(DEFAULT_SLOTS)
    })
}

const DEFAULT_SLOTS: u32 = 1 << 17;

/// Parts of the slots, each with its own lock, its own slots and its own
/// tables (by their shape's hash).
const SHARDS: usize = 32;

/// A table longer than a part's slots over this is made as before.
const LONGEST: u32 = 4;

/// Frames a copy no list bound stays.
const AGE: u64 = 120;

/// Frames before the slots are asked for again when there was no room for
/// them.
const RETRY: u64 = 60;

/// Copies looked at, at most, for room for another (from the one bound
/// longest ago, past those unfinished lists hold).
const WALK: u32 = 512;

/// Copies a shape keeps, at most: as many lists as bind it with other
/// constants before the first of them has run.
const CHAIN: u32 = 64;

const NONE: u32 = u32::MAX;

/// The far tables of a host heap, once it has its slots for them.
#[derive(Default)]
pub(super) struct Place {
    made: OnceLock<Far>,
    /// The frame (plus one) the slots were last asked for in vain; 0: never.
    tried: AtomicU64,
}

/// The slots kept for far tables, and what is in them.
struct Far {
    /// The first of them in the host heap, and how many each part has.
    first: u32,
    per: u32,
    shards: Box<[Mutex<Shard>]>,
    /// For each copy (part * `per` + its place in the part): the lists that
    /// bound it and have not run yet.
    users: Box<[AtomicU32]>,
}

impl Far {
    /// The far tables of `host`, its slots taken now if it has none yet (at
    /// most once in [`RETRY`] frames while there is no room for them).
    fn of(host: &HostHeap) -> Option<&Far> {
        let place = &host.far;
        if let Some(far) = place.made.get() {
            return Some(far);
        }
        let frame = crate::frame::current() + 1;
        let tried = place.tried.load(Relaxed);
        if tried != 0 && frame < tried + RETRY {
            return None;
        }
        place.tried.store(frame, Relaxed);
        let per = (slots().min(host.dynamic / 2) / SHARDS as u32) & !63;
        if per < 64 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(dynamic = host.dynamic, "VICTORY_FAR_TABLES: too few dynamic slots to keep far tables in"));
            return None;
        }
        let total = per * SHARDS as u32;
        let Some(first) = host.dynamic(total) else {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(slots = total, "VICTORY_FAR_TABLES: no free run of dynamic slots for far tables yet (asked again later)");
            });
            return None;
        };
        let far = Far {
            first,
            per,
            shards: (0..SHARDS).map(|_| Mutex::new(Shard::new(per))).collect(),
            users: (0..total).map(|_| AtomicU32::new(0)).collect(),
        };
        match place.made.set(far) {
            Ok(()) => tracing::info!(
                slots = total,
                first,
                "VICTORY_FAR_TABLES: tables reaching past the host heap's end are kept in dynamic slots of their own"
            ),
            // (Another thread took its slots first: these go back.)
            Err(far) => host.release(far.first, total),
        }
        place.made.get()
    }

    /// Copies kept, copies let go that unfinished lists still hold, slots
    /// they take, slots in all.
    #[cfg(feature = "diagnostics")]
    fn census(&self) -> (usize, usize, u32, u32) {
        let mut out = (0, 0, 0, self.per * SHARDS as u32);
        for shard in self.shards.iter() {
            let shard = shard.lock().unwrap_or_else(|e| e.into_inner());
            for entry in shard.entries.iter().filter(|e| e.n > 0) {
                if entry.live {
                    out.0 += 1;
                } else {
                    out.1 += 1;
                }
            }
            out.2 += shard.taken.iter().map(|w| w.count_ones()).sum::<u32>();
        }
        out
    }
}

/// A table kept in a part's slots.
#[derive(Clone, Copy)]
struct Entry {
    /// Its key: its shape ([`shape_of`]).
    key: u64,
    /// The next copy of the same key ([`NONE`]: the last).
    next: u32,
    /// Its slots (0: a free place), from `at` among the part's.
    n: u32,
    at: u32,
    /// The copies bound next after it and next before it ([`NONE`] at the
    /// ends of the part's order).
    newer: u32,
    older: u32,
    /// The frame a list bound it last.
    used: u64,
    /// Found by its key, among its copies (else let go: its slots go once no
    /// unfinished list holds it).
    live: bool,
    /// Whether it holds a constant buffer view.
    constants: bool,
}

/// One of [`SHARDS`] parts of the far tables.
struct Shard {
    /// The copies kept, by key: the first of each key's ([`Entry::next`]).
    map: HashMap<u64, u32, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Every copy with slots, kept or let go (`n` 0: a free place).
    entries: Vec<Entry>,
    spare: Vec<u32>,
    /// The copy bound last, and the one bound longest ago.
    newest: u32,
    oldest: u32,
    /// The part's slots taken, a bit each.
    taken: Vec<u64>,
    per: u32,
    /// For each of its slots, the record it was made from and its stamp
    /// (`None`: made null, the record naming no view).
    words: Box<[[u32; 3]]>,
    stamps: Box<[Option<Stamp>]>,
}

/// What [`Shard::check`] found of a copy whose records are the table's.
enum Check {
    /// Every slot is what a make would make now (after that many were made
    /// again in place).
    Holds(u32),
    /// As `Holds`, but a slot made again has no stamp: bound once more, not
    /// kept.
    Unkept(u32),
    /// A slot is not, and an unfinished list holds the copy.
    Stale,
}

impl Shard {
    fn new(per: u32) -> Shard {
        Shard {
            map: HashMap::default(),
            entries: Vec::new(),
            spare: Vec::new(),
            newest: NONE,
            oldest: NONE,
            taken: vec![0; (per / 64) as usize],
            per,
            words: vec![[0; 3]; per as usize].into_boxed_slice(),
            stamps: vec![None; per as usize].into_boxed_slice(),
        }
    }

    /// How the `n` records of the title's table at `table` are those the copy
    /// at `at` was made from.
    fn alike(&self, at: u32, n: u32, table: u64) -> Alike {
        let mut constants = false;
        for k in 0..n {
            let (was, now) = (self.words[(at + k) as usize], record(table, k));
            if was == now {
                continue;
            }
            if !(constant(was) && constant(now)) {
                return Alike::Other;
            }
            constants = true;
        }
        if constants { Alike::Constants } else { Alike::Same }
    }

    /// The slots of the copy of `n` slots at `at` (host slot `base + at`) whose
    /// record is not the table's at `table` now (constant buffer views,
    /// [`Shard::alike`]) made again from it; the copy no unfinished list
    /// holds. How many, and whether one of them has no stamp.
    fn rewrite(&mut self, host: &HostHeap, base: u32, at: u32, n: u32, table: u64) -> (u32, bool) {
        let (mut made, mut unkept) = (0, false);
        for k in at..at + n {
            let now = record(table, k - at);
            if self.words[k as usize] == now {
                continue;
            }
            self.words[k as usize] = now;
            self.stamps[k as usize] = match make(host, base + k, now, false) {
                Ok((stamp, _)) => stamp,
                Err(_) => {
                    unkept = true;
                    None
                }
            };
            made += 1;
        }
        (made, unkept)
    }

    /// Copy `id` becomes the first of its key's.
    fn link(&mut self, id: u32) {
        let key = self.entries[id as usize].key;
        self.entries[id as usize].next = self.map.get(&key).copied().unwrap_or(NONE);
        self.map.insert(key, id);
    }

    /// Copy `id` is no longer among its key's.
    fn unchain(&mut self, id: u32) {
        let Entry { key, next, .. } = self.entries[id as usize];
        let Some(&first) = self.map.get(&key) else {
            return;
        };
        if first == id {
            if next == NONE {
                self.map.remove(&key);
            } else {
                self.map.insert(key, next);
            }
            return;
        }
        let mut at = first;
        while at != NONE {
            let after = self.entries[at as usize].next;
            if after == id {
                self.entries[at as usize].next = next;
                return;
            }
            at = after;
        }
    }

    /// Whether every slot of the copy of `n` slots at `at` (host slot `base +
    /// at`) is what a make would make now; with `free` (no unfinished list
    /// holds it) a slot that is not is made again in place.
    fn check(&mut self, host: &HostHeap, base: u32, at: u32, n: u32, free: bool) -> Check {
        let (mut remade, mut unkept) = (0, false);
        for k in at..at + n {
            let words = self.words[k as usize];
            if holds(words, &mut self.stamps[k as usize]) {
                continue;
            }
            if !free {
                return Check::Stale;
            }
            // (The records are the same: a constant buffer view among them was
            // allowed when the copy was made, and whether it is now the
            // caller asked.)
            match make(host, base + k, words, false) {
                Ok((stamp, _)) => self.stamps[k as usize] = stamp,
                Err(_) => {
                    self.stamps[k as usize] = None;
                    unkept = true;
                }
            }
            remade += 1;
        }
        if unkept { Check::Unkept(remade) } else { Check::Holds(remade) }
    }

    /// A place for a copy.
    fn place(&mut self, entry: Entry) -> u32 {
        match self.spare.pop() {
            Some(id) => {
                self.entries[id as usize] = entry;
                id
            }
            None => {
                self.entries.push(entry);
                self.entries.len() as u32 - 1
            }
        }
    }

    /// Takes copy `id` out of the part's order.
    fn unlink(&mut self, id: u32) {
        let Entry { newer, older, .. } = self.entries[id as usize];
        match newer {
            NONE => self.newest = older,
            newer => self.entries[newer as usize].older = older,
        }
        match older {
            NONE => self.oldest = newer,
            older => self.entries[older as usize].newer = newer,
        }
    }

    /// Puts copy `id` (out of the order) first: bound last.
    fn push_newest(&mut self, id: u32) {
        let newest = self.newest;
        let entry = &mut self.entries[id as usize];
        (entry.newer, entry.older) = (NONE, newest);
        match newest {
            NONE => self.oldest = id,
            newest => self.entries[newest as usize].newer = id,
        }
        self.newest = id;
    }

    /// Puts copy `id` (out of the order) last: the first to go.
    fn push_oldest(&mut self, id: u32) {
        let oldest = self.oldest;
        let entry = &mut self.entries[id as usize];
        (entry.newer, entry.older) = (oldest, NONE);
        match oldest {
            NONE => self.newest = id,
            oldest => self.entries[oldest as usize].older = id,
        }
        self.oldest = id;
    }

    /// Copy `id` was bound in `frame`.
    fn touch(&mut self, id: u32, frame: u64) {
        self.entries[id as usize].used = frame;
        self.unlink(id);
        self.push_newest(id);
    }

    /// Copy `id` is found by its key no more; its slots go once no unfinished
    /// list holds it (it is put where those go first).
    fn let_go(&mut self, id: u32) {
        if self.entries[id as usize].live {
            self.entries[id as usize].live = false;
            self.unchain(id);
        }
        self.unlink(id);
        self.push_oldest(id);
    }

    /// Copy `id`, which no unfinished list holds, goes: its slots made null
    /// (what they viewed is let go) and free.
    fn evict(&mut self, host: &HostHeap, base: u32, id: u32) {
        let entry = self.entries[id as usize];
        self.unlink(id);
        if entry.live {
            self.unchain(id);
        }
        self.free(host, base, id, entry.n);
    }

    /// The slots of copy `id` (out of the order and the map) go, the first
    /// `made` of them made null; its place is free.
    fn free(&mut self, host: &HostHeap, base: u32, id: u32, made: u32) {
        let Entry { at, n, .. } = self.entries[id as usize];
        for k in at..at + made {
            host.make_null(base + k);
        }
        set_run(&mut self.taken, at, n, false);
        self.entries[id as usize].n = 0;
        self.spare.push(id);
    }

    /// Up to two copies bound longest ago that no unfinished list holds go,
    /// if they were let go or bound [`AGE`] frames or more before `frame`.
    fn age(&mut self, host: &HostHeap, base: u32, users: &[AtomicU32], frame: u64) {
        for _ in 0..2 {
            let id = self.oldest;
            if id == NONE {
                return;
            }
            let entry = self.entries[id as usize];
            if users[id as usize].load(Acquire) != 0 || (entry.live && entry.used + AGE > frame) {
                return;
            }
            count(if entry.live { AGED } else { FREED }, 1);
            self.evict(host, base, id);
        }
    }

    /// `n` free slots in a row, taken: the first's place among the part's.
    /// Copies no unfinished list holds go for them, bound longest ago first.
    fn room(&mut self, host: &HostHeap, base: u32, users: &[AtomicU32], n: u32) -> Option<u32> {
        let mut walked = 0;
        loop {
            if let Some(at) = find_run(&self.taken, self.per, n) {
                set_run(&mut self.taken, at, n, true);
                return Some(at);
            }
            let mut id = self.oldest;
            while id != NONE && users[id as usize].load(Acquire) != 0 {
                walked += 1;
                if walked >= WALK {
                    return None;
                }
                id = self.entries[id as usize].newer;
            }
            if id == NONE {
                return None;
            }
            count(if self.entries[id as usize].live { ROOM } else { FREED }, 1);
            self.evict(host, base, id);
            walked += 1;
            if walked >= WALK {
                return find_run(&self.taken, self.per, n).inspect(|&at| set_run(&mut self.taken, at, n, true));
            }
        }
    }
}

/// How a copy's records are a table's ([`Shard::alike`]).
enum Alike {
    /// All of them.
    Same,
    /// All but some constant buffer views' (another constant buffer view).
    Constants,
    /// Not.
    Other,
}

/// Whether the record `words` names a constant buffer view whole (by its
/// words; a constant buffer view the title's table of entries holds is not
/// one: rare, and keyed as any other).
fn constant(words: [u32; 3]) -> bool {
    words[0] == VIEW_TAG && crate::descriptor::names_constant(words)
}

/// The key of the title's table of `n` records at `table`: its shape, a hash
/// of its length and its records, those of constant buffer views ([`constant`])
/// counted only as such.
fn shape_of(table: u64, n: u32) -> u64 {
    // (Two multiplications a record, as `crate::draw`'s hash of records.)
    let fold = |x: u64, y: u64| {
        let p = u128::from(x) * u128::from(y);
        p as u64 ^ (p >> 64) as u64
    };
    let mut h = fold(u64::from(n) ^ 0x2d35_8dcc_aa6c_78a5, 0x9e37_79b9_7f4a_7c15);
    for k in 0..n {
        let words = record(table, k);
        let [a, b, c] = if constant(words) { [VIEW_TAG, u32::MAX, u32::MAX] } else { words };
        let first = fold(h ^ (u64::from(a) << 32 | u64::from(b)) ^ 0x4b33_a62e_d433_d4a3, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        h = fold(first ^ 0x4d5a_2da5_1de1_aa47, h.rotate_left(23) | 1) ^ first;
    }
    h
}

/// The record at slot `k` of the title's table at `table`.
fn record(table: u64, k: u32) -> [u32; 3] {
    // SAFETY: a descriptor slot in title memory (the caller found the table's
    // last slot in its heap).
    unsafe { ((table + u64::from(k) * 32) as *const [u32; 3]).read_unaligned() }
}

/// Whether the host slot made from the record `words`, kept with `stamp`, is
/// the one a make would make now (a buffer view's stamp is renewed when its
/// copies are found the same again).
fn holds(words: [u32; 3], stamp: &mut Option<Stamp>) -> bool {
    // Made null: the record names no view, and never will (no view's words, a
    // freed entry's generation, a null constant buffer view).
    let Some(made) = stamp.as_mut() else {
        return true;
    };
    // A table entry whose resource the title released since: none now.
    let entry = words[2] >> KIND_SHIFT == 0;
    if entry && ENTRY_GENERATIONS.get(words[1]) != Some(words[2]) {
        return false;
    }
    let was = *made;
    match was {
        // (No table a copy is found in changed since.)
        Stamp::Buffer { moved, .. } if moved == crate::shadow::views_moved() => true,
        // (An entry's view at its generation is of that texture: its stamp is
        // the texture's, as `super::stamp_before` reads it.)
        Stamp::Texture { resource, .. } if entry => texture_stamp(resource as crate::object::This) == Some(was),
        _ => view_at(words[1], words[2]).is_some_and(|view| stamp_holds(&view, made, &mut Held::Same)),
    }
}

/// Why a slot made for a far table was not kept with it ([`make`]).
enum Unmade {
    /// Its view has no stamp.
    Unkept,
    /// A constant buffer view, which is the list's own here: the table is made
    /// as before.
    Constants,
}

/// Makes host slot `index` from the record `words`, as a dynamic slot of a
/// table made afresh is made ([`HostHeap::make_at`], `make_null`): its stamp
/// (`None`: made null for a record of no view), and whether it is a constant
/// buffer view's. With `barred` a constant buffer view is not made.
fn make(host: &HostHeap, index: u32, words: [u32; 3], barred: bool) -> Result<(Option<Stamp>, bool), Unmade> {
    let view = if words[0] == VIEW_TAG { view_at(words[1], words[2]) } else { None };
    let Some(view) = view else {
        host.make_null(index);
        // (A view of placed memory whose shape this thread has no copy of yet
        // may have one later.)
        return if words[0] == VIEW_TAG && words[2] >> KIND_SHIFT == PLACED { Err(Unmade::Unkept) } else { Ok((None, false)) };
    };
    // A constant buffer view: whether it is a null one (made null whatever
    // the copies are, `super::cbv::make`).
    let constant = match view {
        View::Constant(..) if barred || !super::cbv::on() => return Err(Unmade::Constants),
        View::Constant(address, size) => Some(address == 0 || size == 0),
        _ => None,
    };
    // As `super::make_shared` makes a view it keeps: the stamp read before the
    // make, a buffer view's copies as the make found them.
    MADE_ON.set(None);
    NOT_EXACT.set(false);
    let before = match constant {
        Some(false) => Some(Stamp::Buffer { moved: crate::shadow::views_moved(), found: 0, home: 0 }),
        Some(true) => None,
        None => stamp_before(&view),
    };
    let at = host.at(index);
    let kept = make_twinned(&view, at, None);
    let made = kept.is_some();
    if !made {
        null_for(&view, at);
    }
    host.put(index);
    host.keep(index, kept.flatten());
    if constant == Some(true) {
        return Ok((None, true));
    }
    let stamp = match before {
        Some(Stamp::Buffer { moved, .. }) => MADE_ON.take().map(|(found, home)| Stamp::Buffer { moved, found, home }),
        other => other,
    };
    let stamp = stamp.filter(|stamp| {
        made && !NOT_EXACT.get() && !(matches!(stamp, Stamp::Texture { .. }) && crate::resource::show_mapped())
    });
    match stamp {
        Some(stamp) => Ok((Some(stamp), constant.is_some())),
        None => Err(Unmade::Unkept),
    }
}

/// Whether constant buffer views are the list's own in tables made afresh:
/// without `VICTORY_CBV_IN_PLACE` (no raw view of their bytes to keep), and
/// with the switches that copy them per list (`crate::host::place`'s
/// snapshots, `crate::host::direct`).
fn constants_barred() -> bool {
    !super::cbv::on()
        || crate::asked!("VICTORY_PLACED_SNAPSHOT")
        || crate::asked!("VICTORY_PLACED_SHARED")
        || crate::asked!("VICTORY_DIRECT_CONSTANTS")
}

/// The first host slot of a copy of the table of `n` slots at title address
/// `table` in the heap behind title heap `heap`, made only for reaching past
/// the host heap's end: a copy kept of the same records that is what a make
/// would make now; else one of the same shape that no unfinished list holds,
/// its constant buffer views made again from the table's; else the table made
/// now into slots kept for far tables, and kept if every slot has a stamp. The
/// list binding it is noted in `held` (title heap, copy) until it has run
/// ([`release`]). `None`: none to be had, and the caller makes the table as
/// before.
pub(crate) fn bind(host: &HostHeap, heap: usize, table: u64, n: u32, held: &mut Vec<(usize, u32)>) -> Option<u32> {
    let clock = Clock::start();
    if host.sampler || host.raw != 0 {
        excluded(Why::Twins);
        return None;
    }
    let Some(far) = Far::of(host) else {
        excluded(Why::Region);
        return None;
    };
    if n == 0 || n > far.per / LONGEST {
        excluded(Why::Long);
        return None;
    }
    let key = shape_of(table, n);
    let s = (key >> 59) as usize % SHARDS;
    let base = far.first + s as u32 * far.per;
    let per = far.per as usize;
    let users = &far.users[s * per..(s + 1) * per];
    let frame = crate::frame::current();
    let barred = constants_barred();
    let mut shard = far.shards[s].lock().unwrap_or_else(|e| e.into_inner());
    shard.age(host, base, users, frame);
    // The copies of the shape: one of the same records, else the first of
    // other constants that no unfinished list holds.
    let (mut same, mut other, mut copies) = (None, None, 0);
    let mut id = shard.map.get(&key).copied().unwrap_or(NONE);
    while id != NONE && copies < CHAIN {
        let entry = shard.entries[id as usize];
        if entry.n == n {
            match shard.alike(entry.at, n, table) {
                Alike::Same => {
                    same = Some(id);
                    break;
                }
                Alike::Constants if other.is_none() && users[id as usize].load(Acquire) == 0 => other = Some(id),
                _ => {}
            }
        }
        id = entry.next;
        copies += 1;
    }
    if let Some(id) = same {
        let entry = shard.entries[id as usize];
        if entry.constants && barred {
            excluded(Why::Constants);
            return None;
        }
        let free = users[id as usize].load(Acquire) == 0;
        match shard.check(host, base, entry.at, n, free) {
            Check::Holds(remade) => {
                shard.touch(id, frame);
                bound(users, held, (heap, s as u32 * far.per), id, remade, 0, &clock);
                return Some(base + entry.at);
            }
            // (Right now, as made: bound by this list, then let go.)
            Check::Unkept(remade) => {
                shard.let_go(id);
                bound(users, held, (heap, s as u32 * far.per), id, remade, 0, &clock);
                return Some(base + entry.at);
            }
            Check::Stale => {
                shard.let_go(id);
                count(STALE, 1);
            }
        }
    }
    if let Some(id) = other {
        let entry = shard.entries[id as usize];
        if barred {
            excluded(Why::Constants);
            return None;
        }
        let (rewritten, unkept) = shard.rewrite(host, base, entry.at, n, table);
        // (No unfinished list holds it: whatever else no longer holds is made
        // again in place.)
        let checked = shard.check(host, base, entry.at, n, true);
        let remade = match checked {
            Check::Holds(remade) if !unkept => {
                shard.touch(id, frame);
                remade
            }
            Check::Holds(remade) | Check::Unkept(remade) => {
                shard.let_go(id);
                remade
            }
            Check::Stale => 0,
        };
        bound(users, held, (heap, s as u32 * far.per), id, remade, rewritten, &clock);
        return Some(base + entry.at);
    }
    if copies >= CHAIN {
        excluded(Why::Busy);
        return None;
    }
    // (Known by their words, before any slot is made.)
    if barred && (0..n).any(|k| constant(record(table, k))) {
        excluded(Why::Constants);
        return None;
    }
    let Some(at) = shard.room(host, base, users, n) else {
        excluded(Why::Room);
        return None;
    };
    let id = shard.place(Entry { key, next: NONE, n, at, newer: NONE, older: NONE, used: frame, live: false, constants: false });
    let (mut unkept, mut constants) = (false, false);
    for k in 0..n {
        let words = record(table, k);
        shard.words[(at + k) as usize] = words;
        match make(host, base + at + k, words, barred) {
            Ok((stamp, constant)) => {
                shard.stamps[(at + k) as usize] = stamp;
                constants |= constant;
            }
            Err(Unmade::Unkept) => {
                shard.stamps[(at + k) as usize] = None;
                unkept = true;
            }
            // (A table entry that is a constant buffer view: its constants are
            // the list's own. What was made goes.)
            Err(Unmade::Constants) => {
                shard.free(host, base, id, k);
                excluded(Why::Constants);
                return None;
            }
        }
    }
    shard.entries[id as usize].constants = constants;
    if unkept {
        shard.push_oldest(id);
        count(UNKEPT, 1);
    } else {
        shard.entries[id as usize].live = true;
        shard.link(id);
        shard.push_newest(id);
        count(MISS, 1);
    }
    // (Under the part's lock: no other bind lets it go before.)
    users[id as usize].fetch_add(1, AcqRel);
    drop(shard);
    held.push((heap, s as u32 * far.per + id));
    crate::slow_calls::fresh_table();
    clock.add(MISS_NS);
    Some(base + at)
}

/// Copy `id` of a part (whose copies are numbered from `heap.1` among the far
/// tables' of title heap `heap.0`) bound from what was kept, after `remade`
/// of its slots were made again for their stamps and `rewritten` for their
/// constant buffer views: the list noted (under the part's lock, so that no
/// bind lets it go first), counted.
fn bound(
    users: &[AtomicU32],
    held: &mut Vec<(usize, u32)>,
    heap: (usize, u32),
    id: u32,
    remade: u32,
    rewritten: u32,
    clock: &Clock,
) {
    users[id as usize].fetch_add(1, AcqRel);
    held.push((heap.0, heap.1 + id));
    count(HIT, 1);
    if remade > 0 {
        count(REFRESHED, 1);
        count(REMADE, u64::from(remade));
    }
    if rewritten > 0 {
        count(REWRITTEN, 1);
        count(REWRITTEN_SLOTS, u64::from(rewritten));
    }
    clock.add(HIT_NS);
}

/// The lists that bound copies `ids` ([`bind`]'s `held`) of `host`'s far
/// tables have run, or are let go: they hold them no more.
pub(crate) fn release(host: &HostHeap, ids: impl Iterator<Item = u32>) {
    let Some(far) = host.far.made.get() else {
        return;
    };
    for id in ids {
        if let Some(users) = far.users.get(id as usize) {
            let _ = users.fetch_update(AcqRel, Acquire, |n| n.checked_sub(1));
        }
    }
}

/// `n` free bits in a row among the first `len` (a multiple of 64) of
/// `bits`, the first free run from the start: the first one's place.
fn find_run(bits: &[u64], len: u32, n: u32) -> Option<u32> {
    let (mut start, mut run, mut i) = (0u32, 0u32, 0u32);
    while i < len {
        let word = bits[(i / 64) as usize];
        let whole = i.is_multiple_of(64);
        if whole && word == u64::MAX {
            run = 0;
            i += 64;
            continue;
        }
        if whole && word == 0 {
            if run == 0 {
                start = i;
            }
            run += 64;
            i += 64;
        } else if (word >> (i % 64)) & 1 == 1 {
            run = 0;
            i += 1;
            continue;
        } else {
            if run == 0 {
                start = i;
            }
            run += 1;
            i += 1;
        }
        if run >= n {
            return Some(start);
        }
    }
    None
}

/// Bits `[at, at + n)` of `bits` set to `on`.
fn set_run(bits: &mut [u64], at: u32, n: u32, on: bool) {
    for i in at..at + n {
        let (word, bit) = ((i / 64) as usize, 1u64 << (i % 64));
        if on {
            bits[word] |= bit;
        } else {
            bits[word] &= !bit;
        }
    }
}

/// Why a far table was made as before ([`excluded`]): its place among the
/// frame line's counters.
#[derive(Clone, Copy)]
pub(crate) enum Why {
    /// Made afresh for a 16-bit view shown converted as well.
    Halves = 11,
    /// Made afresh for constants of its own ([`constants_barred`], or a table
    /// of constant buffer views a program picks by index).
    Constants,
    /// Longer than [`LONGEST`] allows.
    Long,
    /// No room that no unfinished list holds.
    Room,
    /// No slots for far tables (yet).
    Region,
    /// A heap with raw twins.
    Twins,
    /// [`CHAIN`] copies of its shape, unfinished lists holding them all.
    Busy,
}

/// A far table is made as before, for `why`.
pub(crate) fn excluded(why: Why) {
    count(why as usize, 1);
}

// The frame line's counters (with diagnostics).
const HIT: usize = 0;
const REFRESHED: usize = 1;
const REMADE: usize = 2;
const MISS: usize = 3;
const UNKEPT: usize = 4;
const ROOM: usize = 5;
const AGED: usize = 6;
const FREED: usize = 7;
const STALE: usize = 8;
const REWRITTEN: usize = 9;
const REWRITTEN_SLOTS: usize = 10;
const HIT_NS: usize = 18;
const MISS_NS: usize = 19;
#[cfg(feature = "diagnostics")]
const COUNTED: usize = 20;

/// Since the last frame line: copies bound, those bound after slots of them
/// were made again in place, those slots; tables made and kept, made and not
/// kept; copies let go for room, for age, after they were no longer kept;
/// found changed while unfinished lists held them; copies bound after their
/// constant buffer views were made again from the table's, those slots; made
/// as before by why ([`Why`]); nanoseconds of binds from a copy, of makes.
#[cfg(feature = "diagnostics")]
static COUNTS: [crate::striped::Striped; COUNTED] = [const { crate::striped::Striped::new() }; COUNTED];

/// Adds `n` to counter `which` (with diagnostics).
fn count(which: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    COUNTS[which].add(n);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (which, n);
}

/// When a bind began (with diagnostics).
struct Clock {
    #[cfg(feature = "diagnostics")]
    at: std::time::Instant,
}

impl Clock {
    fn start() -> Clock {
        Clock {
            #[cfg(feature = "diagnostics")]
            at: std::time::Instant::now(),
        }
    }

    /// The time since it began, to counter `which`.
    fn add(&self, which: usize) {
        #[cfg(feature = "diagnostics")]
        COUNTS[which].add(self.at.elapsed().as_nanos() as u64);
        #[cfg(not(feature = "diagnostics"))]
        let _ = which;
    }
}

/// For the frame-rate line (`super::stamped_line`), with the switch on or
/// anything counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let c: [f64; COUNTED] = std::array::from_fn(|i| COUNTS[i].take() as f64 / frames);
    if !on() && c.iter().all(|&n| n == 0.0) {
        return;
    }
    let (kept, held, slots, all) =
        crate::descriptor::with_view_heap(|host| host.far.made.get().map(Far::census)).flatten().unwrap_or_default();
    let [hits, refreshed, remade, made, unkept, room, aged, freed, stale, rewritten, rewritten_slots] = std::array::from_fn(|i| c[i]);
    let [halves, constants, long, no_room, region, twins, busy] = std::array::from_fn(|i| c[Why::Halves as usize + i]);
    let (hit_ms, make_ms) = (c[HIT_NS] / 1e6, c[MISS_NS] / 1e6);
    let makes = made + unkept;
    let per_make = if makes > 0.0 { make_ms / makes } else { 0.0 };
    // (Each bind from a copy at what a make cost here: these makes made every
    // view with the driver, a table made afresh copies some.)
    let saved = hits * per_make - hit_ms;
    let (age, shards, chain) = (AGE, SHARDS, CHAIN);
    tracing::info!(
        "far tables (past the host heap's end) per frame (VICTORY_FAR_TABLES {}): {hits:.0} bound from a copy kept \
         ({refreshed:.0} of them after {remade:.0} slots were made again in place), {made:.0} made and kept, {unkept:.0} \
         made and not kept (a view without a stamp); {rewritten:.0} bound after {rewritten_slots:.0} constant buffer views \
         were made again from the table's; copies let go: {room:.0} for room, {aged:.0} unbound for {age} frames, \
         {freed:.0} no longer kept once their lists ran, {stale:.0} found changed while lists held them; made as before: \
         {halves:.0} with a 16-bit view shown converted, {constants:.0} for constants of their own, {long:.0} longer \
         than a quarter of a part's slots, {no_room:.0} for want of room, {busy:.0} with {chain} copies of their shape \
         held, {region:.0} without slots for them, {twins:.0} on a heap with raw twins; {kept} copies kept and {held} \
         let go and not freed yet, in {slots} of {all} slots ({shards} parts); {hit_ms:.2} ms binding copies, {make_ms:.2} ms \
         making ({:.0} us a table): about {saved:.2} ms saved (each copy bound at a make's cost)",
        if on() { "on" } else { "off" },
        per_make * 1e3,
    );
}

#[cfg(test)]
mod tests {
    use super::{find_run, set_run};

    #[test]
    fn a_run_is_found_first_from_the_start() {
        let mut bits = [0u64; 4];
        assert_eq!(find_run(&bits, 256, 1), Some(0));
        assert_eq!(find_run(&bits, 256, 256), Some(0));
        assert_eq!(find_run(&bits, 256, 257), None);
        set_run(&mut bits, 0, 10, true);
        assert_eq!(find_run(&bits, 256, 5), Some(10));
        set_run(&mut bits, 12, 1, true);
        // (Two free at 10 and 11, then taken at 12.)
        assert_eq!(find_run(&bits, 256, 2), Some(10));
        assert_eq!(find_run(&bits, 256, 3), Some(13));
        // A run across words.
        set_run(&mut bits, 13, 50, true);
        assert_eq!(find_run(&bits, 256, 100), Some(63));
        // Whole words taken are passed over.
        set_run(&mut bits, 0, 256, true);
        assert_eq!(find_run(&bits, 256, 1), None);
        set_run(&mut bits, 255, 1, false);
        assert_eq!(find_run(&bits, 256, 1), Some(255));
        assert_eq!(find_run(&bits, 256, 2), None);
        set_run(&mut bits, 128, 64, false);
        assert_eq!(find_run(&bits, 256, 64), Some(128));
        assert_eq!(find_run(&bits, 256, 65), None);
    }

    #[test]
    fn runs_set_and_cleared_are_exact() {
        let mut bits = [0u64; 2];
        set_run(&mut bits, 60, 8, true);
        assert_eq!(bits, [0xf << 60, 0xf]);
        set_run(&mut bits, 62, 4, false);
        assert_eq!(bits, [0x3 << 60, 0xc]);
    }
}
