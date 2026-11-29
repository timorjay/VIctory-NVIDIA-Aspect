//! Answers of `shadow::find` a thread remembers by the range they serve
//! (`VICTORY_SHADOW_MEMO`), and the last changes of the buffers' map by the
//! starts they touched (`VICTORY_SHADOW_RING`): the pure part, with its tests
//! (also run on Linux in a scratch copy).
//!
//! A lookup ([`super::lookup`]) walks the buffers' map down from the ask's
//! address, at most 64 entries, for the first that ends at or past the ask's
//! end; with none, it asks the map of windows outside buffers. Its answer for
//! an ask `[a, e)` depends on nothing else:
//! - a buffer `B` (start `b`, end `h`) with no other entry whose key lies
//!   between `B`'s and `(h, 0)` answers every ask with `b <= a` and `e <= h`:
//!   the walk from any such `a` meets `B` first ([`no_nested`]);
//! - a window `(s, n)` answers every ask that names it ([`super::window_of`])
//!   while no buffer starts in `[s, s + n)` and the 64 entries below `s` all
//!   end at or before `s` ([`clear_below`]): the walk from any `a` in the
//!   window then sees those 64 and no other, and none of them reaches `e`.
//!
//! What changes the answer is a change of the map at a start the walk can
//! meet: in `[b, a]` for a buffer, in `[the 64th entry's start, s + n)` for a
//! window ([`Region::floor`]), or a copy taken out of an entry there
//! (`in_place_let_go`, told as every start below its end). A change at a start
//! below that cannot reach the walk: an entry inserted below the answer (or
//! below the 64th) is not met before it, one removed there leaves the 64 met
//! the same.

use std::sync::atomic::{AtomicU64, Ordering, fence};

/// Changes of the buffers' map kept ([`Ring`]): a remembered answer older
/// than so many changes is asked again.
pub(super) const KEPT: usize = 64;

/// One change: its number (0 while it is written) and the starts it may have
/// touched, `[lo, hi)`.
struct Slot {
    number: AtomicU64,
    lo: AtomicU64,
    hi: AtomicU64,
}

/// The last [`KEPT`] changes of the buffers' map, each with the starts it
/// may have touched. Written by the one thread that holds the map's write
/// lock, before the count of changes moves to the change's number; read by
/// any thread without a lock (a sequence lock per slot).
pub(super) struct Ring([Slot; KEPT]);

impl Ring {
    pub(super) const fn new() -> Ring {
        Ring([const {
            Slot {
                number: AtomicU64::new(0),
                lo: AtomicU64::new(0),
                hi: AtomicU64::new(0),
            }
        }; KEPT])
    }

    /// Change `number` may touch the entries that start in `[lo, hi)` (an
    /// empty range: none). The caller holds the map's write lock, and moves
    /// the count to `number` after this.
    pub(super) fn put(&self, number: u64, lo: u64, hi: u64) {
        let slot = &self.0[number as usize % KEPT];
        slot.number.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        slot.lo.store(lo, Ordering::Relaxed);
        slot.hi.store(hi, Ordering::Relaxed);
        slot.number.store(number, Ordering::Release);
    }

    /// Change `number`'s starts, if the slot still holds it.
    fn get(&self, number: u64) -> Option<(u64, u64)> {
        let slot = &self.0[number as usize % KEPT];
        if slot.number.load(Ordering::Acquire) != number {
            return None;
        }
        let (lo, hi) = (slot.lo.load(Ordering::Relaxed), slot.hi.load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        (slot.number.load(Ordering::Relaxed) == number).then_some((lo, hi))
    }

    /// Whether none of the changes after `from` up to and including `to`
    /// touched a start in `[lo, hi)`; `false` where that is not known (too
    /// many, or a slot written again meanwhile).
    pub(super) fn clear_of(&self, from: u64, to: u64, lo: u64, hi: u64) -> bool {
        if to < from || to - from > KEPT as u64 {
            return false;
        }
        (from + 1..=to).all(|number| self.get(number).is_some_and(|(a, b)| !(a < hi && lo < b)))
    }
}

/// What a remembered answer serves, and since when.
pub(super) struct Region<T> {
    /// Asks `[a, e)` with `lo <= a` and `e <= hi`.
    pub(super) lo: u64,
    pub(super) hi: u64,
    /// A window outside buffers: its key, which the ask must name. `None`:
    /// a buffer's copy.
    pub(super) window: Option<(u64, u64)>,
    /// Changes of the buffers' map at starts in `[floor, hi)` may change it.
    pub(super) floor: u64,
    /// The count of the buffers' changes, and (windows) of the windows', it
    /// was answered at.
    pub(super) buffers: u64,
    pub(super) windows: u64,
    pub(super) answer: std::sync::Weak<T>,
}

/// The answers one thread remembers ([`Region`]s), the last ones made first
/// to go.
pub(super) struct Memo<T> {
    regions: Vec<Region<T>>,
    next: usize,
}

/// Regions a thread remembers.
pub(super) const REGIONS: usize = 8;

impl<T> Memo<T> {
    pub(super) const fn new() -> Memo<T> {
        Memo { regions: Vec::new(), next: 0 }
    }

    /// The region that serves an ask of `[a, e)` naming window `named` (what
    /// it would be answered with were it outside buffers; `None` where that
    /// is not the window it names alone), if one is remembered.
    pub(super) fn serving(&mut self, a: u64, e: u64, named: Option<(u64, u64)>) -> Option<&mut Region<T>> {
        self.regions
            .iter_mut()
            .find(|r| r.lo <= a && e <= r.hi && r.window.is_none_or(|w| Some(w) == named))
    }

    /// Remembers `region` in place of one that serves the same range, or of
    /// the oldest.
    pub(super) fn remember(&mut self, region: Region<T>) {
        if let Some(there) = self
            .regions
            .iter_mut()
            .find(|r| (r.lo, r.hi, r.window) == (region.lo, region.hi, region.window))
        {
            *there = region;
            return;
        }
        if self.regions.len() < REGIONS {
            self.regions.push(region);
            return;
        }
        self.regions[self.next] = region;
        self.next = (self.next + 1) % REGIONS;
    }

    /// Forgets the region that serves `[a, e)` this way (it was found stale).
    pub(super) fn forget(&mut self, a: u64, e: u64, named: Option<(u64, u64)>) {
        self.regions.retain(|r| !(r.lo <= a && e <= r.hi && r.window.is_none_or(|w| Some(w) == named)));
        self.next %= REGIONS;
    }
}

/// How far the lookup walks down the map.
pub(super) const WALK: usize = 64;

/// Whether no entry of `map` other than the one at `key` (which ends at
/// `end`) has a key between `key` and `(end, 0)`: every ask inside the entry
/// then finds it first.
pub(super) fn no_nested<V>(map: &std::collections::BTreeMap<(u64, usize), V>, key: (u64, usize), end: u64) -> bool {
    use std::ops::Bound::Excluded;
    end > key.0 && map.range((Excluded(key), Excluded((end, 0)))).next().is_none()
}

/// For a window `[start, end)` outside buffers: whether no entry starts in
/// it and the [`WALK`] entries below it all end at or before `start`, and if
/// so the lowest start among those (0 when there are fewer: then all are).
pub(super) fn clear_below<V>(
    map: &std::collections::BTreeMap<(u64, usize), V>,
    end_of: impl Fn(&V) -> u64,
    start: u64,
    end: u64,
) -> Option<u64> {
    if map.range((start, 0)..(end, 0)).next().is_some() {
        return None;
    }
    let mut floor = 0;
    let mut met = 0;
    for (key, value) in map.range(..(start, 0)).rev().take(WALK) {
        if end_of(value) > start {
            return None;
        }
        floor = key.0;
        met += 1;
    }
    Some(if met == WALK { floor } else { 0 })
}

/// Whether a remembered answer still stands for the counts now (`buffers`
/// of the map's changes, `windows` of the windows'), with `ring` the changes
/// kept (`None`: only an unchanged count will do).
pub(super) fn stands<T>(region: &Region<T>, buffers: u64, windows: u64, ring: Option<&Ring>) -> bool {
    if region.window.is_some() && windows != region.windows {
        return false;
    }
    buffers == region.buffers || ring.is_some_and(|ring| ring.clear_of(region.buffers, buffers, region.floor, region.hi))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn random(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// The lookup's walk (`shadow::lookup`): the first of the 64 entries at
    /// or below `a` that reaches `e`.
    fn walk(map: &BTreeMap<(u64, usize), (u64, Arc<u64>)>, a: u64, e: u64) -> Option<((u64, usize), Arc<u64>)> {
        map.range(..=(a, usize::MAX)).rev().take(WALK).find(|(_, v)| v.0 >= e).map(|(k, v)| (*k, v.1.clone()))
    }

    /// A ring slot written over is not read as the change it held.
    #[test]
    fn the_ring_knows_only_what_it_holds() {
        let ring = Ring::new();
        for n in 1..=KEPT as u64 + 5 {
            ring.put(n, n * 10, n * 10 + 1);
        }
        assert!(ring.get(3).is_none());
        assert_eq!(ring.get(KEPT as u64 + 5), Some(((KEPT as u64 + 5) * 10, (KEPT as u64 + 5) * 10 + 1)));
        assert!(ring.clear_of(KEPT as u64, KEPT as u64 + 5, 0, 10));
        assert!(!ring.clear_of(KEPT as u64, KEPT as u64 + 5, 0, (KEPT as u64 + 2) * 10 + 1));
        // Too far back: not known.
        assert!(!ring.clear_of(1, KEPT as u64 + 5, 0, 1));
        assert!(ring.clear_of(7, 7, 0, u64::MAX));
    }

    /// One writer putting changes, readers asking: a change read is one
    /// that was put (its starts are its number's), never a mix.
    #[test]
    fn the_ring_is_read_whole_while_written() {
        let ring = Ring::new();
        let count = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                for n in 1..200_000u64 {
                    ring.put(n, n, n + 1);
                    count.store(n, Ordering::SeqCst);
                }
            });
            for _ in 0..3 {
                s.spawn(|| {
                    let mut seen = 0u64;
                    while seen < 199_000 {
                        let now = count.load(Ordering::SeqCst);
                        for n in now.saturating_sub(KEPT as u64 - 1).max(1)..=now {
                            if let Some((lo, hi)) = ring.get(n) {
                                assert_eq!((lo, hi), (n, n + 1));
                                seen = seen.max(n);
                            }
                        }
                    }
                });
            }
        });
    }

    /// Random maps of nested buffers, changed at random: wherever a
    /// remembered region says it stands (by an unchanged count, or by the
    /// ring), its answer is the walk's, for random asks inside it.
    #[test]
    fn a_region_that_stands_answers_as_the_walk() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let ring = Ring::new();
        let (mut stood, mut by_ring, mut asked) = (0u64, 0u64, 0u64);
        for _round in 0..60 {
            let mut map: BTreeMap<(u64, usize), (u64, Arc<u64>)> = BTreeMap::new();
            let mut count = 0u64;
            let mut resource = 1usize;
            let mut change = |map: &mut BTreeMap<(u64, usize), (u64, Arc<u64>)>, count: &mut u64, seed: &mut u64| {
                *count += 1;
                if map.len() > 20 && random(seed).is_multiple_of(3) {
                    let i = (random(seed) % map.len() as u64) as usize;
                    let key = *map.keys().nth(i).expect("there");
                    ring.put(*count, key.0, key.0 + 1);
                    map.remove(&key);
                } else {
                    let start = random(seed) % 20_000;
                    let len = 1 + random(seed) % if random(seed).is_multiple_of(40) { 3000 } else { 200 };
                    resource += 1;
                    ring.put(*count, start, start + 1);
                    map.insert((start, resource), (start + len, Arc::new(start)));
                }
            };
            for _ in 0..150 {
                change(&mut map, &mut count, &mut seed);
            }
            let mut memo: Memo<u64> = Memo::new();
            let mut hot = [0u64; 8].map(|_| random(&mut seed) % 21_000);
            for _ in 0..3000 {
                if random(&mut seed).is_multiple_of(4) {
                    change(&mut map, &mut count, &mut seed);
                }
                // Mostly near a few hot places, as draws ask.
                if random(&mut seed).is_multiple_of(200) {
                    hot[(random(&mut seed) % 8) as usize] = random(&mut seed) % 21_000;
                }
                let a = match random(&mut seed) % 5 {
                    0 => random(&mut seed) % 21_000,
                    _ => hot[(random(&mut seed) % 8) as usize] + random(&mut seed) % 30,
                };
                let e = a + 1 + random(&mut seed) % 16;
                // A window of 64 on its grid, as `window_of` names it.
                let named = (a & !63, e.next_multiple_of(64) - (a & !63));
                let truth = walk(&map, a, e);
                asked += 1;
                if let Some(region) = memo.serving(a, e, Some(named)) {
                    let windows = 0;
                    let ring_on = random(&mut seed).is_multiple_of(2);
                    if stands(region, count, windows, ring_on.then_some(&ring)) {
                        stood += 1;
                        by_ring += u64::from(region.buffers != count);
                        let got = region.answer.upgrade();
                        match (&truth, region.window) {
                            (Some((_, shadow)), None) => assert!(got.is_some_and(|g| Arc::ptr_eq(&g, shadow)), "a buffer"),
                            (None, Some(_)) => {}
                            _ => panic!("remembered {:?} for {a}..{e}, the walk finds {:?}", region.window, truth.map(|t| t.0)),
                        }
                        region.buffers = count;
                        continue;
                    }
                    memo.forget(a, e, Some(named));
                }
                match truth {
                    Some((key, shadow)) => {
                        let end = map[&key].0;
                        if no_nested(&map, key, end) {
                            memo.remember(Region { lo: key.0, hi: end, window: None, floor: key.0, buffers: count, windows: 0, answer: Arc::downgrade(&shadow) });
                        }
                    }
                    None => {
                        if a >= named.0 && e <= named.0 + named.1
                            && let Some(floor) = clear_below(&map, |v| v.0, named.0, named.0 + named.1)
                        {
                            memo.remember(Region {
                                lo: named.0,
                                hi: named.0 + named.1,
                                window: Some(named),
                                floor,
                                buffers: count,
                                windows: 0,
                                answer: std::sync::Weak::new(),
                            });
                        }
                    }
                }
            }
        }
        // The model must have exercised both ways of standing.
        assert!(stood > asked / 10 && by_ring > stood / 20, "stood {stood} of {asked}, {by_ring} by the ring");
    }

    /// `clear_below` with 64 entries below and one that reaches into the
    /// window; `no_nested` with one inside and one at the same start.
    #[test]
    fn regions_are_cut_where_the_walk_could_differ() {
        let mut map: BTreeMap<(u64, usize), u64> = BTreeMap::new();
        for i in 0..70u64 {
            map.insert((i * 10, i as usize), i * 10 + 5);
        }
        // Window [1000, 1064): the 64 below start at 60..=690.
        assert_eq!(clear_below(&map, |v| *v, 1000, 1064), Some(60));
        map.insert((990, 99), 1001);
        assert_eq!(clear_below(&map, |v| *v, 1000, 1064), None);
        map.remove(&(990, 99));
        map.insert((1010, 100), 1020);
        assert_eq!(clear_below(&map, |v| *v, 1000, 1064), None);
        let few: BTreeMap<(u64, usize), u64> = [((5, 1), 8)].into();
        assert_eq!(clear_below(&few, |v| *v, 100, 164), Some(0));
        let mut map: BTreeMap<(u64, usize), u64> = [((100, 1), 200)].into();
        assert!(no_nested(&map, (100, 1), 200));
        map.insert((150, 2), 160);
        assert!(!no_nested(&map, (100, 1), 200));
        map.remove(&(150, 2));
        map.insert((100, 3), 120);
        assert!(!no_nested(&map, (100, 1), 200));
        assert!(no_nested(&map, (100, 3), 120));
    }
}
