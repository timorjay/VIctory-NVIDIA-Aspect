//! What a list's steps refresh, found once when the list is closed, by the
//! thread that closes it (`VICTORY_LIST_FRONTS`, [`on`]).
//!
//! The thread that prepares a submission went through every step of its
//! lists twice before the first refresh: for the span of each copy's
//! refreshes, which the submission's one asking asks the write watch about
//! and the look at copies under flights' writes reads ([`Batch::copy_spans`]),
//! and for what is refreshed in front of the steps
//! ([`Batch::refresh_front`], [`super::front_spans`]). Both are sums of what
//! each list's steps say by themselves ([`Fronts`]), so each list's part is
//! found as it is closed (`HostList::close`), on the thread that recorded it,
//! and the submission joins the parts in order: per copy the lists' spans
//! ([`Batch::spans_by_fronts`]), and the lists' folds of their touches
//! ([`Join`]), which give `front_spans`' spans, span for span, in the same
//! order (`fronts_tests`).
//!
//! A list whose steps have no fronts (closed while the switch was off) makes
//! the whole submission go through the steps, as before. A list's steps do
//! not change between its close and its reset (they are only pushed while it
//! is recorded, and the refreshes still to come are put among them at the
//! close, before its fronts are found), and its fronts are let go of at its
//! reset with them: on the reaper's thread where the lists of landed flights
//! are reset there. A list named twice in a submission is joined twice, as
//! its steps were gone through twice.
//!
//! From ReZOnGithub/VIctory-lap 0ced255 ("What a list's steps refresh is
//! found once, at its close", ReZ, 28 Nov; with its `fold_touches`,
//! `join_keys` and their test from the renderer port #6 planning there), as
//! another fork took it (`LIST_FRONTS`: the
//! submitting thread -0.81 +-0.27 ms a frame standing, RTX 4060 Ti; its check
//! mode: 78,426 fronts compared in play, none that differed; VIctory-lap's
//! A/B ab_g10: frame median -0.68 +-0.14 ms). GPL-3.0. Here behind
//! `crate::asked!` (off; `VICTORY_AB` can turn it while the title runs:
//! lists closed while it was off are gone through by their steps), with
//! `VICTORY_LIST_FRONTS_CHECK=1` to compare both ways in play.

use super::{Batch, ByCopy, HostList, Step, Touch, front_spans};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// What a closed list's steps say of its refreshes ([`fronts_of`]).
#[derive(Default)]
pub(super) struct Fronts {
    /// Per copy the list refreshes, in the order of its first refresh: the
    /// copy's address, the copy, and the span of all its refreshes (what
    /// [`Batch::copy_spans`] keeps per copy).
    asked: Vec<(usize, Arc<crate::shadow::Shadow>, usize, usize)>,
    /// Per copy the list refreshes or gives to shaders, in the order of its
    /// first touch: the span its refreshes cover before the list first gives
    /// it to shaders (`usize::MAX, 0`: none), and whether it does
    /// ([`fold_touches`]; what [`Join`] takes).
    copies: Vec<(usize, usize, usize, bool)>,
    /// The textures its steps bring up to date, in order.
    textures: Vec<Arc<crate::texture::Staging>>,
}

/// Whether a submission takes what its lists refresh from their fronts
/// (`VICTORY_LIST_FRONTS=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs).
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_LIST_FRONTS")
}

/// `VICTORY_LIST_FRONTS_CHECK=1` (read once): the steps are gone through as
/// well, what they give is used, and the two are compared (the frame line's
/// warnings; must never differ).
fn check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_LIST_FRONTS_CHECK"))
}

/// Whether a list being closed finds its fronts: the switch is on, or the
/// check asks for them.
pub(super) fn kept() -> bool {
    on() || check()
}

/// A list's [`Fronts`], from its steps: one pass.
pub(super) fn fronts_of(steps: &[Step]) -> Fronts {
    let mut asked: Vec<(usize, Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    let mut textures: Vec<Arc<crate::texture::Staging>> = Vec::new();
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut last = usize::MAX;
    let touches = steps.iter().filter_map(|step| match step {
        Step::Refresh(shadow, from, len) => {
            let key = Arc::as_ptr(shadow) as usize;
            // (Most come several times on end.)
            let i = if asked.get(last).is_some_and(|a| a.0 == key) {
                last
            } else {
                *at.entry(key).or_insert_with(|| {
                    asked.push((key, shadow.clone(), usize::MAX, 0));
                    asked.len() - 1
                })
            };
            last = i;
            let a = &mut asked[i];
            (a.2, a.3) = (a.2.min(*from), a.3.max(*from + *len));
            Some(Touch::Refresh(key, *from, *from + *len))
        }
        Step::GpuWrite(shadow, ..) => Some(Touch::Write(Arc::as_ptr(shadow) as usize)),
        Step::Texture(staging) => {
            textures.push(staging.clone());
            None
        }
        _ => None,
    });
    let copies = fold_touches(touches);
    Fronts { asked, copies, textures }
}

/// Touches of one list, per copy in the order of their first touch: the span
/// of its refreshes before its first write by shaders, and whether it is
/// written.
fn fold_touches(touches: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize, bool)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut copies: Vec<(usize, usize, usize, bool)> = Vec::new();
    let mut last = usize::MAX;
    for touch in touches {
        let (key, range) = match touch {
            Touch::Refresh(key, from, to) => (key, Some((from, to))),
            Touch::Write(key) => (key, None),
            _ => continue,
        };
        // (Most come several times on end.)
        let i = if copies.get(last).is_some_and(|c| c.0 == key) {
            last
        } else {
            *at.entry(key).or_insert_with(|| {
                copies.push((key, usize::MAX, 0, false));
                copies.len() - 1
            })
        };
        last = i;
        let c = &mut copies[i];
        match range {
            Some((from, to)) if !c.3 => (c.1, c.2) = (c.1.min(from), c.2.max(to)),
            Some(_) => {}
            None => c.3 = true,
        }
    }
    copies
}

/// [`front_spans`] of a submission's lists, joined from their folds
/// ([`fold_touches`]) one list at a time, in order.
#[derive(Default)]
struct Join {
    at: ByCopy<usize>,
    spans: Vec<(usize, usize, usize)>,
    /// The part that last gave each copy of `spans` to shaders (0: none).
    given: Vec<u32>,
    /// The part of the submission the next list is in, less one.
    part: u32,
}

impl Join {
    /// The next list's fold; `new_part`: a new part of the submission begins
    /// with it.
    fn list(&mut self, new_part: bool, copies: &[(usize, usize, usize, bool)]) {
        if self.part == 0 {
            self.part = 1;
        }
        if new_part {
            self.part += 1;
        }
        for &(key, from, to, written) in copies {
            let i = *self.at.entry(key).or_insert_with(|| {
                self.spans.push((key, usize::MAX, 0));
                self.given.push(0);
                self.spans.len() - 1
            });
            // What the list refreshes before it writes the copy counts unless
            // an earlier list of this part gave the copy to shaders.
            if self.given[i] != self.part && from < to {
                let span = &mut self.spans[i];
                (span.1, span.2) = (span.1.min(from), span.2.max(to));
            }
            if written {
                self.given[i] = self.part;
            }
        }
    }

    fn spans(mut self) -> Vec<(usize, usize, usize)> {
        self.spans.retain(|s| s.1 < s.2);
        self.spans
    }
}

/// [`front_spans`] of the lists whose folds are `lists`, a new part of the
/// submission beginning at each of `parts`.
#[cfg(test)]
fn join_keys<'a>(lists: impl Iterator<Item = &'a [(usize, usize, usize, bool)]>, parts: &[usize]) -> Vec<(usize, usize, usize)> {
    let mut join = Join::default();
    for (n, copies) in lists.enumerate() {
        join.list(parts.contains(&n), copies);
    }
    join.spans()
}

/// Whether every one of `runs` has its fronts.
fn all_kept(runs: &[&HostList]) -> bool {
    runs.iter().all(|list| list.fronts().is_some())
}

/// `VICTORY_LIST_FRONTS_CHECK`, since the start: comparisons of the copies'
/// spans and of the spans refreshed in front, and those that differed (must
/// be 0).
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A comparison of `VICTORY_LIST_FRONTS_CHECK`: counted, said if it differed
/// (the first eight times and then at powers of two), and every 4,096th
/// time the counts so far.
fn compared(what: usize, same: bool, steps: usize, kept: usize) {
    let n = CHECKED[what].fetch_add(1, Ordering::Relaxed) + 1;
    if !same {
        let bad = CHECKED[what + 1].fetch_add(1, Ordering::Relaxed) + 1;
        if bad <= 8 || bad.is_power_of_two() {
            let of = if what == 0 { "the copies' spans (the one asking)" } else { "what is refreshed in front" };
            tracing::warn!(bad, steps, kept, "a submission's lists' fronts differ from their steps: {of} (VICTORY_LIST_FRONTS_CHECK)");
        }
    }
    if n.is_multiple_of(4096) {
        tracing::info!(
            "lists' fronts against their steps since the start (VICTORY_LIST_FRONTS_CHECK): the copies' spans {} compared, {} differed; \
             refreshed in front {} compared, {} differed (must be 0)",
            CHECKED[0].load(Ordering::Relaxed),
            CHECKED[1].load(Ordering::Relaxed),
            CHECKED[2].load(Ordering::Relaxed),
            CHECKED[3].load(Ordering::Relaxed)
        );
    }
}

impl Batch {
    /// [`Batch::copy_spans`] from the fronts of `runs`, if they all have
    /// them (else nothing is changed): per copy, in the order the copies
    /// first come, the span of all its refreshes.
    pub(super) fn spans_by_fronts(&mut self, runs: &[&HostList]) -> bool {
        if !all_kept(runs) {
            return false;
        }
        self.spans.clear();
        self.spans_at.clear();
        for list in runs {
            let fronts = list.fronts();
            let Some(fronts) = fronts.as_ref() else {
                continue;
            };
            for (key, shadow, from, to) in &fronts.asked {
                match self.spans_at.entry(*key) {
                    std::collections::hash_map::Entry::Occupied(at) => {
                        let span = &mut self.spans[*at.get()];
                        (span.1, span.2) = (span.1.min(*from), span.2.max(*to));
                    }
                    std::collections::hash_map::Entry::Vacant(place) => {
                        place.insert(self.spans.len());
                        self.spans.push((shadow.clone(), *from, *to));
                    }
                }
            }
        }
        if check() {
            let kept: Vec<(usize, usize, usize)> = self.spans.iter().map(|s| (Arc::as_ptr(&s.0) as usize, s.1, s.2)).collect();
            let steps = asked_by_steps(runs);
            compared(0, kept == steps, steps.len(), kept.len());
        }
        true
    }

    /// What [`Batch::refresh_front`] refreshes in front of the steps of
    /// `runs` (a new part beginning at each of `parts`), by copy address, and
    /// the textures due put in `due`: from the lists' fronts if they all have
    /// them, else from their steps, as before.
    pub(super) fn front_found(&mut self, runs: &[&HostList], parts: &[usize], due: &mut Vec<Arc<crate::texture::Staging>>) -> Vec<(usize, usize, usize)> {
        let wide = super::wide_textures();
        if on() && all_kept(runs) {
            let mut join = Join::default();
            for (n, list) in runs.iter().enumerate() {
                let fronts = list.fronts();
                let Some(fronts) = fronts.as_ref() else {
                    continue;
                };
                join.list(parts.contains(&n), &fronts.copies);
                if wide {
                    for staging in &fronts.textures {
                        if self.texture_due(staging, staging.memory()) {
                            due.push(staging.clone());
                        }
                    }
                }
            }
            let found = join.spans();
            if check() {
                let steps = front_spans(touches_of(runs, parts).into_iter());
                compared(2, found == steps, steps.len(), found.len());
            }
            return found;
        }
        self.touches.clear();
        for (n, list) in runs.iter().enumerate() {
            if parts.contains(&n) {
                self.touches.push(Touch::Part);
            }
            for step in &list.deferred().copies {
                match step {
                    Step::Refresh(shadow, at, len) => {
                        self.touches.push(Touch::Refresh(Arc::as_ptr(shadow) as usize, *at, *at + *len));
                    }
                    Step::GpuWrite(shadow, ..) => self.touches.push(Touch::Write(Arc::as_ptr(shadow) as usize)),
                    Step::Texture(staging) if wide => {
                        if self.texture_due(staging, staging.memory()) {
                            due.push(staging.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        front_spans(self.touches.drain(..))
    }
}

/// [`Batch::copy_spans`]' spans by the steps of `runs`, by copy address (for
/// the check).
fn asked_by_steps(runs: &[&HostList]) -> Vec<(usize, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            let Step::Refresh(shadow, address, len) = step else {
                continue;
            };
            let key = Arc::as_ptr(shadow) as usize;
            let i = *at.entry(key).or_insert_with(|| {
                spans.push((key, *address, *address + *len));
                spans.len() - 1
            });
            let span = &mut spans[i];
            (span.1, span.2) = (span.1.min(*address), span.2.max(*address + *len));
        }
    }
    spans
}

/// The touches of `runs`' steps as [`Batch::refresh_front`] goes through
/// them (for the check).
fn touches_of(runs: &[&HostList], parts: &[usize]) -> Vec<Touch> {
    let mut touches = Vec::new();
    for (n, list) in runs.iter().enumerate() {
        if parts.contains(&n) {
            touches.push(Touch::Part);
        }
        for step in &list.deferred().copies {
            match step {
                Step::Refresh(shadow, at, len) => touches.push(Touch::Refresh(Arc::as_ptr(shadow) as usize, *at, *at + *len)),
                Step::GpuWrite(shadow, ..) => touches.push(Touch::Write(Arc::as_ptr(shadow) as usize)),
                _ => {}
            }
        }
    }
    touches
}

#[cfg(test)]
mod fronts_tests {
    use super::{Touch, fold_touches, front_spans, join_keys};

    /// Random submissions of lists (refreshes and shaders' writes of a few
    /// copies, new parts now and then, a list named twice now and then):
    /// each list folded on its own and the folds joined in order give what
    /// the whole submission's touches give, span for span, in the same order
    /// (VIctory-lap's test of renderer port #6's planning).
    #[test]
    fn lists_folded_apart_and_joined_give_the_submissions_spans() {
        let mut seed = 0x9e37_79b9_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..3000 {
            let lists = 1 + next(8);
            let copies = 1 + next(6);
            let mut parts = Vec::new();
            let mut whole: Vec<Touch> = Vec::new();
            let mut folds: Vec<Vec<(usize, usize, usize, bool)>> = Vec::new();
            let mut steps: Vec<Vec<(bool, usize, usize, usize)>> = Vec::new();
            for n in 0..lists {
                if n > 0 && next(4) == 0 {
                    parts.push(n);
                    whole.push(Touch::Part);
                }
                // (Now and then the list before, again.)
                let mine: Vec<(bool, usize, usize, usize)> = if n > 0 && next(6) == 0 {
                    steps[n - 1].clone()
                } else {
                    (0..next(12))
                        .map(|_| {
                            let key = 0x1000 * (1 + next(copies));
                            if next(5) == 0 {
                                (true, key, 0, 0)
                            } else {
                                let from = next(100);
                                (false, key, from, from + 1 + next(50))
                            }
                        })
                        .collect()
                };
                let touch = |&(write, key, from, to): &(bool, usize, usize, usize)| if write { Touch::Write(key) } else { Touch::Refresh(key, from, to) };
                whole.extend(mine.iter().map(touch));
                folds.push(fold_touches(mine.iter().map(touch)));
                steps.push(mine);
            }
            let want = front_spans(whole.into_iter());
            let got = join_keys(folds.iter().map(|f| f.as_slice()), &parts);
            assert_eq!(got, want, "parts {parts:?}");
        }
    }

    /// A part that begins with the first list counts as the second, as
    /// `front_spans` counts a `Touch::Part` before any step.
    #[test]
    fn a_part_may_begin_with_the_first_list() {
        let lists = [vec![(0x1000, 5, 9, true)], vec![(0x1000, 0, 4, false)]];
        let want = front_spans([Touch::Part, Touch::Refresh(0x1000, 5, 9), Touch::Write(0x1000), Touch::Refresh(0x1000, 0, 4)].into_iter());
        assert_eq!(join_keys(lists.iter().map(|l| l.as_slice()), &[0]), want);
    }
}
