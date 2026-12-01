//! Where a thread's view of a record was found last in a recording's set
//! (`ListViews`), by a cheap hash of the record (`VICTORY_LISTED_HINT`,
//! [`on`]). Pure but for the switch's read.
//!
//! `HostHeap::make_listed` looks every slot of a fresh table up by its record
//! in the set's map (`ListViews::made`): twelve bytes hashed by
//! `crate::host::AddressHash` (a byte a round, thirteen dependent multiplies
//! with the length) and a probe of a map of up to 4,096 views, some 62,000
//! times a frame on the title's recording threads, almost all of them finding
//! a view made before. Here a small table, indexed by one multiply of the
//! record's words, says where the record's view was the last time; the view
//! at that place is taken if it is of the same record, and the map is asked
//! only if it is not.
//!
//! The same place either way: a set puts a view of a record in only when the
//! record is not in its map, and fills the map and the views together (and
//! empties them together), so a record has at most one view in a set, and
//! the map names that view's place for it. A view at the hinted place made of
//! the same words is that one. A hint from before the set was emptied, or of
//! another record that shares the entry, finds another record or no view
//! there, and the map answers as before.

/// Whether `make_listed` asks the hint before the map
/// (`VICTORY_LISTED_HINT=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs: a hint is taken only once checked against
/// the view it names, so ones noted before it was turned off are still
/// exact).
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_LISTED_HINT")
}

/// Bits of a hint's index.
const BITS: u32 = 12;
/// Hints a set keeps: as many as a set has views at most (`ListViews::SLOTS`
/// descriptors, two a view).
const SLOTS: usize = 1 << BITS;
/// No hint (no place reaches it: a set has fewer than 4,096 views).
const NONE: u16 = u16::MAX;
const _: () = assert!(SLOTS <= NONE as usize);

/// A set's hints: the place of the view last found or made for a record, by
/// [`Hints::at`] of the record. Taken when first noted (8 KiB).
#[derive(Default)]
pub(super) struct Hints(Option<Box<[u16; SLOTS]>>);

impl Hints {
    /// The entry of `words` (a tag, an entry or payload, a generation with
    /// the record's kind): one multiply of the words folded together.
    fn at(words: [u32; 3]) -> usize {
        let key = words[1] ^ words[2].rotate_left(16) ^ words[0].rotate_left(7);
        (key.wrapping_mul(0x9E37_79B1) >> (32 - BITS)) as usize
    }

    /// The place hinted for `words`, not yet checked.
    fn get(&self, words: [u32; 3]) -> Option<u32> {
        let place = self.0.as_ref()?[Self::at(words)];
        (place != NONE).then_some(u32::from(place))
    }

    /// The view of `words` is at `place`.
    pub(super) fn note(&mut self, words: [u32; 3], place: u32) {
        let Ok(place) = u16::try_from(place) else {
            return;
        };
        if place == NONE {
            return;
        }
        self.0.get_or_insert_with(|| Box::new([NONE; SLOTS]))[Self::at(words)] = place;
    }
}

/// The place of the view of `words` among `views` (`of` gives a view's
/// record): the hinted one if the view there is of `words`, else what
/// `look_up` says (the map), noted for the next time.
pub(super) fn place<T>(
    hints: &mut Hints,
    views: &[T],
    of: impl Fn(&T) -> [u32; 3],
    words: [u32; 3],
    look_up: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    if let Some(place) = hints.get(words)
        && views.get(place as usize).is_some_and(|v| of(v) == words)
    {
        return Some(place);
    }
    // (Counted where the hint missed only: the hits are the views looked up
    // less these, with no add at every slot.)
    #[cfg(feature = "diagnostics")]
    ASKED.add(1);
    let found = look_up();
    if let Some(place) = found {
        hints.note(words, place);
    }
    found
}

/// Since the last frame line: records the map was asked for with the hints
/// on (their place was not hinted, or the hint named another record's view).
#[cfg(feature = "diagnostics")]
static ASKED: crate::striped::Striped = crate::striped::Striped::new();

/// For the frame-rate line, from `listed_line`: of `looked` views of lists'
/// tables looked up a frame, those the map was asked for.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64, looked: f64) {
    let asked = ASKED.take() as f64 / frames;
    if !on() && asked == 0.0 {
        return;
    }
    tracing::info!(
        "views of lists' tables per frame (VICTORY_LISTED_HINT {}): {asked:.0} of {looked:.0} looked up in the \
         recording's map, the rest found at the place hinted",
        if on() { "on" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::{Hints, NONE, place};
    use std::collections::HashMap;

    /// Records as the title's are: a tag, an entry index, a generation.
    fn records(n: u32) -> Vec<[u32; 3]> {
        (0..n).map(|i| [0x5649_4557, 1000 + 7 * i, 1 + i % 3]).collect()
    }

    /// A set filled with `records` in order, as `make_listed` fills one: the
    /// map, and the views (by their records).
    fn filled(records: &[[u32; 3]]) -> (HashMap<[u32; 3], u32>, Vec<[u32; 3]>) {
        let map = records.iter().enumerate().map(|(i, &w)| (w, i as u32)).collect();
        (map, records.to_vec())
    }

    /// Looked up through the hints (twice, the second time hinted), the place
    /// of every record is the map's, and a record not in the set has none.
    #[test]
    fn a_hinted_place_is_the_map_s() {
        let all = records(4000);
        let (map, views) = filled(&all);
        let mut hints = Hints::default();
        for _ in 0..2 {
            for &words in &all {
                let found = place(&mut hints, &views, |v| *v, words, || map.get(&words).copied());
                assert_eq!(found, map.get(&words).copied());
            }
        }
        let absent = [0x5649_4557, 3, 9];
        assert_eq!(place(&mut hints, &views, |v| *v, absent, || map.get(&absent).copied()), None);
    }

    /// A hint that names a view of another record (the set emptied and filled
    /// again in another order, or a record sharing the entry) is not taken:
    /// the map answers, and the map's place is hinted from then on.
    #[test]
    fn a_hint_of_another_record_is_not_taken() {
        let first = records(300);
        let (_, old) = filled(&first);
        let mut hints = Hints::default();
        for (i, &words) in first.iter().enumerate() {
            hints.note(words, i as u32);
        }
        let mut again = first.clone();
        again.reverse();
        let (map, views) = filled(&again);
        assert_ne!(old, views);
        for &words in &first {
            let found = place(&mut hints, &views, |v| *v, words, || map.get(&words).copied());
            assert_eq!(found, map.get(&words).copied());
            // From then on, hinted where the map says.
            assert_eq!(hints.get(words).map(|p| views[p as usize]), Some(words));
        }
        // Emptied: a hint names no view.
        let none: Vec<[u32; 3]> = Vec::new();
        assert_eq!(place(&mut hints, &none, |v| *v, first[0], || None), None);
    }

    /// Records that share an entry: the last noted is hinted, the other found
    /// by the map, both at their own places.
    #[test]
    fn records_sharing_an_entry_are_each_found_at_their_own_place() {
        let a = [0x5649_4557, 5, 1];
        let at = Hints::at(a);
        let b = (6..1_000_000u32).map(|i| [0x5649_4557, i, 1]).find(|&w| Hints::at(w) == at).unwrap();
        let (map, views) = filled(&[a, b]);
        let mut hints = Hints::default();
        for _ in 0..3 {
            for words in [a, b, b, a] {
                assert_eq!(place(&mut hints, &views, |v| *v, words, || map.get(&words).copied()), map.get(&words).copied());
            }
        }
    }

    /// No place reaches the empty mark, and one past what a hint holds is not
    /// noted.
    #[test]
    fn places_past_a_hint_are_not_noted() {
        let mut hints = Hints::default();
        hints.note([1, 2, 3], u32::from(NONE));
        hints.note([1, 2, 3], 70_000);
        assert_eq!(hints.get([1, 2, 3]), None);
        hints.note([1, 2, 3], 4095);
        assert_eq!(hints.get([1, 2, 3]), Some(4095));
    }
}
