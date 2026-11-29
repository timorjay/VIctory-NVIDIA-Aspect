//! Which of a thread's kept sets of views a recording uses
//! (`VICTORY_LISTED_KEEP`, `super::listed_keep`). Pure: its tests run
//! anywhere.

/// What [`bring_first`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// The set first in `kept` is the recording's own.
    Kept,
    /// The set first in `kept` is a new one or the one used longest ago:
    /// the caller empties it for the recording.
    Emptied,
}

/// Puts the set of `kept` (newest first) that `of` says is the recording's
/// first, keeping at most `most` sets (at least one): the recording's own if
/// one is kept, else a new one while there are fewer than `most` (`None` if
/// `new` cannot make one), else the one used longest ago. With `most` 1 this
/// is one set, emptied whenever another recording uses it.
pub(crate) fn bring_first<T>(
    kept: &mut Vec<T>,
    recording: u64,
    most: usize,
    of: impl Fn(&T) -> u64,
    new: impl FnOnce() -> Option<T>,
) -> Option<Found> {
    let most = most.max(1);
    kept.truncate(most);
    if let Some(at) = kept.iter().position(|v| of(v) == recording) {
        kept[..=at].rotate_right(1);
        return Some(Found::Kept);
    }
    if kept.len() < most {
        kept.push(new()?);
    }
    kept.rotate_right(1);
    Some(Found::Emptied)
}

#[cfg(test)]
mod tests {
    use super::{Found, bring_first};

    /// A set: its recording, and what it made.
    type Set = (u64, Vec<u32>);

    fn bring(kept: &mut Vec<Set>, recording: u64, most: usize) -> Found {
        let found = bring_first(kept, recording, most, |s| s.0, || Some((0, Vec::new()))).unwrap();
        if found == Found::Emptied {
            kept[0] = (recording, Vec::new());
        }
        found
    }

    fn order(kept: &[Set]) -> Vec<u64> {
        kept.iter().map(|s| s.0).collect()
    }

    #[test]
    fn one_set_is_emptied_for_every_other_recording() {
        let mut kept = Vec::new();
        assert_eq!(bring(&mut kept, 1, 1), Found::Emptied);
        kept[0].1.push(10);
        assert_eq!(bring(&mut kept, 1, 1), Found::Kept);
        assert_eq!(kept[0].1, [10]);
        assert_eq!(bring(&mut kept, 2, 1), Found::Emptied);
        assert_eq!(bring(&mut kept, 1, 1), Found::Emptied);
        assert!(kept[0].1.is_empty());
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn two_recordings_in_turn_keep_their_sets() {
        let mut kept = Vec::new();
        assert_eq!(bring(&mut kept, 1, 4), Found::Emptied);
        kept[0].1.push(10);
        assert_eq!(bring(&mut kept, 2, 4), Found::Emptied);
        kept[0].1.push(20);
        for _ in 0..3 {
            assert_eq!(bring(&mut kept, 1, 4), Found::Kept);
            assert_eq!(kept[0], (1, vec![10]));
            assert_eq!(bring(&mut kept, 2, 4), Found::Kept);
            assert_eq!(kept[0], (2, vec![20]));
        }
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn the_set_used_longest_ago_goes_first() {
        let mut kept = Vec::new();
        for r in 1..=4 {
            assert_eq!(bring(&mut kept, r, 4), Found::Emptied);
        }
        assert_eq!(order(&kept), [4, 3, 2, 1]);
        // 2 used again: newest.
        assert_eq!(bring(&mut kept, 2, 4), Found::Kept);
        assert_eq!(order(&kept), [2, 4, 3, 1]);
        // A fifth takes 1's, the one used longest ago.
        assert_eq!(bring(&mut kept, 5, 4), Found::Emptied);
        assert_eq!(order(&kept), [5, 2, 4, 3]);
        assert_eq!(bring(&mut kept, 1, 4), Found::Emptied);
        assert_eq!(order(&kept), [1, 5, 2, 4]);
    }

    #[test]
    fn fewer_sets_allowed_drops_the_oldest() {
        let mut kept = Vec::new();
        for r in 1..=4 {
            bring(&mut kept, r, 4);
        }
        // Switched off: the newest stays, and is the recording's if it is.
        assert_eq!(bring(&mut kept, 4, 1), Found::Kept);
        assert_eq!(order(&kept), [4]);
        // A recording kept before but let go is made anew.
        assert_eq!(bring(&mut kept, 3, 1), Found::Emptied);
        assert_eq!(order(&kept), [3]);
    }

    #[test]
    fn no_set_without_one_made() {
        let mut kept: Vec<Set> = Vec::new();
        assert_eq!(bring_first(&mut kept, 1, 4, |s| s.0, || None), None);
        assert!(kept.is_empty());
        // With one made, a full list needs no new one.
        bring(&mut kept, 1, 1);
        assert_eq!(bring_first(&mut kept, 2, 1, |s| s.0, || None), Some(Found::Emptied));
    }
}
