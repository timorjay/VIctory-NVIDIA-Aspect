//! A submission's steps walked once for what its one asking asks about and
//! what is refreshed in front of its steps (`VICTORY_ONE_WALK=1`; off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs:
//! each submission decides; only with the refreshes in front,
//! `VICTORY_JOIN_PARTS` or `VICTORY_REFRESH_FRONT`, which the launcher sets).
//!
//! Before, the submitting thread walked every step of a submission's lists
//! (each list's steps under its lock) for the asking (`Batch::copy_spans`:
//! per copy the span of its refreshes), and again in front of the steps
//! (`Batch::refresh_front`: the touches, then [`front_spans`]' table, and the
//! textures due). With the switch the first walk also takes what the second
//! did: per copy what is refreshed in front of the steps (up to its first
//! write by shaders in each part of the submission), and the textures, in
//! order. `refresh_front` then takes them from there.
//!
//! Ported from Biskwit/VIctory-reloaded 0217262 ("perf(host): a submission's
//! steps walked once", `VICTORY_ONE_WALK`, GPL-3.0-or-later). There it also
//! spared the looks at refresh stamps (`VICTORY_REFRESH_STAMPS`, rejected
//! here, so that part is not taken): the walk in front was 1.06 ms a frame of
//! the submitting thread, the asking's 0.40; in-run A/B -0.55 and -0.60 ms a
//! frame (i9-12900K + RTX 4090). Its companion `VICTORY_STALE_WALKED` (the
//! copies under flights' writes from the same walk) is this tree's already:
//! `Batch::stale_under_flights` takes them from `copy_spans`.
//!
//! The same copies, spans, order and textures come out either way: the
//! front's table is [`front_spans`]' own rule (tested against it below), and
//! the textures are asked whether they are due ([`Batch::texture_due`]) in
//! the same order, with the memory they had at the walk, where they were
//! asked before. The walk is kept only for the submission it was made for
//! (its lists and parts); anything else walks as before.

use super::*;

/// Whether the asking's walk takes what the refreshes in front need too.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_ONE_WALK")
}

/// Per copy (by address), what is refreshed in front of a submission's
/// steps: [`front_spans`]' rule, fed a step at a time.
#[derive(Default)]
pub(super) struct Front {
    at: ByCopy<usize>,
    /// (Copy, from, to), in the order they come.
    spans: Vec<(usize, usize, usize)>,
    /// The part that last gave each to shaders (0: none).
    given: Vec<u32>,
    part: u32,
    last: usize,
}

impl Front {
    fn new() -> Front {
        Front { part: 1, last: usize::MAX, ..Front::default() }
    }

    /// Where `copy` is, put there if it was not.
    fn place(&mut self, copy: usize) -> usize {
        let (spans, given) = (&mut self.spans, &mut self.given);
        *self.at.entry(copy).or_insert_with(|| {
            spans.push((copy, usize::MAX, 0));
            given.push(0);
            spans.len() - 1
        })
    }

    /// A refresh of `[from, to)` of `copy`.
    fn refresh(&mut self, copy: usize, from: usize, to: usize) {
        // (Most come several times on end.)
        let i = if self.spans.get(self.last).is_some_and(|s| s.0 == copy) { self.last } else { self.place(copy) };
        self.last = i;
        if self.given[i] != self.part {
            let span = &mut self.spans[i];
            (span.1, span.2) = (span.1.min(from), span.2.max(to));
        }
    }

    /// `copy` is given to shaders.
    fn write(&mut self, copy: usize) {
        let i = self.place(copy);
        self.given[i] = self.part;
    }

    /// Another part of the submission begins.
    fn next_part(&mut self) {
        self.part += 1;
    }

    /// What is refreshed in front, as [`front_spans`] gives it.
    fn spans(mut self) -> Vec<(usize, usize, usize)> {
        self.spans.retain(|s| s.1 < s.2);
        self.spans
    }
}

/// What the one walk found for a submission's refreshes in front.
pub(super) struct Walked {
    front: Front,
    /// Its texture steps, in order, with their memory at the walk.
    textures: Vec<(std::sync::Arc<crate::texture::Staging>, (usize, usize))>,
    /// The submission it was made for: its first list, how many, its parts.
    of: (usize, usize, Vec<usize>),
}

/// The submission `runs`, `parts` stands for, to tell it again.
fn of(runs: &[&HostList], parts: &[usize]) -> (usize, usize, Vec<usize>) {
    (runs.first().map_or(0, |list| std::ptr::from_ref(*list) as usize), runs.len(), parts.to_vec())
}

impl Walked {
    /// Whether it was made for `runs`, `parts`.
    pub(super) fn fits(&self, runs: &[&HostList], parts: &[usize]) -> bool {
        self.of == of(runs, parts)
    }

    /// For `batch`'s refreshes in front: what is refreshed there, per copy;
    /// the textures due go to `due`, in order (as the walk in front did).
    pub(super) fn front(self, batch: &mut Batch, due: &mut Vec<std::sync::Arc<crate::texture::Staging>>) -> Vec<(usize, usize, usize)> {
        if wide_textures() {
            for (staging, memory) in self.textures {
                if batch.texture_due(&staging, memory) {
                    due.push(staging);
                }
            }
        }
        STATS.fetch_add(1, Ordering::Relaxed);
        self.front.spans()
    }
}

/// Submissions whose refreshes in front came from the one walk, since the
/// last frame-rate line.
static STATS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Batch {
    /// [`Batch::copy_spans`], and with [`on`] (and the refreshes in front)
    /// in the same walk what those need ([`Walked`]), for `runs`, a new part
    /// beginning at each of `parts`.
    pub(super) fn copy_spans_for(&mut self, runs: &[&HostList], parts: &[usize]) {
        if !(on() && refresh_front()) {
            self.walked = None;
            return self.copy_spans(runs);
        }
        self.spans.clear();
        self.spans_at.clear();
        let mut front = Front::new();
        let mut textures = Vec::new();
        // (Most come several times on end.)
        let mut last = (0, 0);
        for (n, list) in runs.iter().enumerate() {
            if parts.contains(&n) {
                front.next_part();
            }
            for step in &list.deferred().copies {
                match step {
                    // As `copy_spans` takes them.
                    Step::Refresh(shadow, address, len) => {
                        let (from, to) = (*address, *address + *len);
                        let key = std::sync::Arc::as_ptr(shadow) as usize;
                        let at = if last.0 == key && key != 0 {
                            last.1
                        } else {
                            match self.spans_at.entry(key) {
                                std::collections::hash_map::Entry::Occupied(at) => *at.get(),
                                std::collections::hash_map::Entry::Vacant(place) => {
                                    place.insert(self.spans.len());
                                    self.spans.push((shadow.clone(), from, to));
                                    self.spans.len() - 1
                                }
                            }
                        };
                        last = (key, at);
                        let span = &mut self.spans[at];
                        (span.1, span.2) = (span.1.min(from), span.2.max(to));
                        front.refresh(key, from, to);
                    }
                    Step::GpuWrite(shadow, ..) => front.write(std::sync::Arc::as_ptr(shadow) as usize),
                    Step::Texture(staging) => textures.push((staging.clone(), staging.memory())),
                    _ => {}
                }
            }
        }
        self.walked = Some(Walked {
            front,
            textures,
            of: of(runs, parts),
        });
    }
}

/// For the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let walked = STATS.swap(0, Ordering::Relaxed) as f64;
    if walked == 0.0 && !on() {
        return;
    }
    tracing::info!(
        "submissions whose refreshes in front came from the asking's walk, per frame: {:.1} (VICTORY_ONE_WALK is {})",
        walked / frames.max(1.0),
        if on() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::super::{Touch, front_spans};
    use super::Front;

    /// The same steps through [`Front`] and through [`front_spans`]: the same
    /// copies, spans and order.
    #[test]
    fn the_one_walk_finds_what_front_spans_finds() {
        use Touch::{Nothing, Part, Refresh, Title, Write};
        let cases: [Vec<Touch>; 4] = [
            vec![
                Refresh(1, 10, 20),
                Refresh(1, 12, 25),
                Refresh(2, 0, 5),
                Nothing,
                Write(1),
                Refresh(1, 0, 100),
                Write(3),
                Refresh(3, 1, 2),
                Title,
                Refresh(4, 7, 9),
                Part,
                Refresh(1, 30, 40),
                Write(4),
                Refresh(4, 0, 9),
            ],
            vec![Write(5), Refresh(5, 0, 4), Part, Refresh(5, 8, 9), Refresh(6, 1, 3), Refresh(5, 2, 3)],
            vec![Part, Part, Refresh(7, 3, 4), Write(7), Part, Refresh(7, 0, 9)],
            vec![],
        ];
        for steps in cases {
            let mut front = Front::new();
            for step in &steps {
                match *step {
                    Refresh(copy, from, to) => front.refresh(copy, from, to),
                    Write(copy) => front.write(copy),
                    Part => front.next_part(),
                    Title | Nothing => {}
                }
            }
            let copy = |s: &Touch| match *s {
                Refresh(a, b, c) => Refresh(a, b, c),
                Write(a) => Write(a),
                Part => Part,
                Title => Title,
                Nothing => Nothing,
            };
            assert_eq!(front.spans(), front_spans(steps.iter().map(copy)));
        }
    }
}
