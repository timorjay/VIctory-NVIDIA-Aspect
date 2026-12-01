//! What the card's timeline (`super`) adds up to: a frame's batches, read
//! back, into sums of the card's ticks, and the log's lines and the dump's
//! text made of them. Plain numbers; the stamps are [`super::timed`]'s.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;

/// What a part of a batch is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    /// A title list, with the prelude of ours that runs just before it, by
    /// the first pipeline the list binds: the same pass from frame to frame.
    Title(Arc<str>),
    /// Work of ours, by kind.
    Ours(&'static str),
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Key::Title(first) => write!(f, "title list, first pipeline {first}"),
            Key::Ours(kind) => write!(f, "ours: {kind}"),
        }
    }
}

/// A batch of lists the card ran between stamps of ours, read back.
#[derive(Clone, Debug)]
pub(super) struct Batch {
    /// What sent it: title submissions, the copy-back's fetches, ...
    pub(super) kind: &'static str,
    /// What it stood behind on the queue, if known.
    pub(super) behind: Option<&'static str>,
    /// When the PC sent it, on the card's clock (0: not known).
    pub(super) sent: u64,
    /// The card's ticks at the start of each part, then at the end.
    pub(super) stamps: Vec<u64>,
    /// What each part is (one fewer than `stamps`).
    pub(super) parts: Vec<Key>,
}

/// A batch that stood behind nothing known on the queue waited for this.
pub(super) const HAND_OVER: &str = "the system's hand-over to the card";

/// The card's time on one pass, in ticks.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub(super) struct Pass {
    pub(super) ticks: u64,
    pub(super) runs: u64,
    pub(super) longest: u64,
}

/// What the frames read since the last line add up to, in the card's ticks.
#[derive(Default, Debug)]
pub(super) struct Sums {
    pub(super) frames: u64,
    /// From the end of the work of the frame before each to the end of its
    /// own.
    pub(super) window: u64,
    /// The card working on something of the drawing queue's.
    pub(super) busy: u64,
    /// The title's lists (with their preludes), and ours by kind.
    pub(super) title: u64,
    pub(super) ours: HashMap<&'static str, u64>,
    /// The card idle, nothing sent yet: by what was sent next.
    pub(super) waiting: HashMap<&'static str, u64>,
    /// The card idle, the next batch sent and not begun: by what it stood
    /// behind.
    pub(super) late: HashMap<&'static str, u64>,
    pub(super) passes: HashMap<Key, Pass>,
    pub(super) batches: u64,
    pub(super) longest: u64,
    /// Batches sent without stamps (none free), and stamps never written.
    pub(super) skipped: u64,
    pub(super) lost: u64,
}

impl Sums {
    /// Adds a frame's batches. `last` is the card's end of everything read
    /// before them (0: nothing yet), moved to the end of these. With `dump`
    /// (the frame's number, the card's ticks a millisecond) the frame as
    /// text.
    pub(super) fn frame(
        &mut self,
        last: &mut u64,
        mut batches: Vec<Batch>,
        dump: Option<(u64, f64)>,
    ) -> Option<String> {
        batches.retain(|b| {
            b.stamps.len() == b.parts.len() + 1
                && b.stamps[0] != 0
                && b.stamps[b.stamps.len() - 1] >= b.stamps[0]
        });
        batches.sort_by_key(|b| b.stamps[0]);
        let from = match (*last, batches.first()) {
            (_, None) => return None,
            (0, Some(b)) => b.stamps[0],
            (last, Some(_)) => last,
        };
        let mut text = dump.map(|_| String::new());
        let (mut busy, mut idle) = (0u64, 0u64);
        for b in &batches {
            let (start, end) = (b.stamps[0], b.stamps[b.stamps.len() - 1]);
            let (mut gap, mut waited) = (0, 0);
            if *last != 0 && start > *last {
                gap = start - *last;
                waited = if b.sent > *last {
                    (b.sent - *last).min(gap)
                } else {
                    0
                };
                *self.waiting.entry(b.kind).or_default() += waited;
                *self.late.entry(b.behind.unwrap_or(HAND_OVER)).or_default() += gap - waited;
                idle += gap;
            }
            busy += end.saturating_sub(start.max(*last));
            self.batches += 1;
            self.longest = self.longest.max(end - start);
            for (key, two) in b.parts.iter().zip(b.stamps.windows(2)) {
                let took = two[1].saturating_sub(two[0]);
                match key {
                    Key::Title(_) => self.title += took,
                    Key::Ours(kind) => *self.ours.entry(*kind).or_default() += took,
                }
                let pass = self.passes.entry(key.clone()).or_default();
                pass.ticks += took;
                pass.runs += 1;
                pass.longest = pass.longest.max(took);
            }
            if let (Some(text), Some((_, per_ms))) = (text.as_mut(), dump) {
                let at = |ticks: u64| (ticks as f64 - from as f64) / per_ms;
                let ms = |ticks: u64| ticks as f64 / per_ms;
                let _ = write!(
                    text,
                    "  +{:.3} .. +{:.3} ms  {} ({:.3} ms)",
                    at(start),
                    at(end),
                    b.kind,
                    ms(end - start)
                );
                if b.sent != 0 {
                    let _ = write!(text, ", sent at {:+.3}", at(b.sent));
                }
                if gap != 0 {
                    let _ = write!(
                        text,
                        "; the card idle {:.3} ms before it: {:.3} with nothing sent, {:.3} sent and waiting ({})",
                        ms(gap),
                        ms(waited),
                        ms(gap - waited),
                        b.behind.unwrap_or(HAND_OVER)
                    );
                }
                text.push('\n');
                for (key, two) in b.parts.iter().zip(b.stamps.windows(2)) {
                    let _ = writeln!(
                        text,
                        "      {:8.3} ms  {key}",
                        ms(two[1].saturating_sub(two[0]))
                    );
                }
            }
            *last = (*last).max(end);
        }
        self.frames += 1;
        self.busy += busy;
        self.window += last.saturating_sub(from);
        let (text, (frame, per_ms)) = (text?, dump?);
        let ms = |ticks: u64| ticks as f64 / per_ms;
        Some(format!(
            "frame {frame}: {:.3} ms from the end of the work before it to the end of its own; the card working {:.3} ms, \
             idle {:.3} ms; {} batches (times from the end of the work before the frame)\n{text}\n",
            ms(last.saturating_sub(from)),
            ms(busy),
            ms(idle),
            batches.len()
        ))
    }

    /// The log's lines: the sums per frame, then the passes that took the
    /// card longest. `per_ms`: the card's ticks a millisecond.
    pub(super) fn lines(&self, per_ms: f64, top: usize) -> Vec<String> {
        if self.frames == 0 {
            return vec![format!(
                "the card's own timeline (VICTORY_GPU_TIMELINE): no frame read since the last line \
                 ({} batches not stamped, {} never read)",
                self.skipped, self.lost
            )];
        }
        let frames = self.frames as f64;
        let ms = |ticks: u64| ticks as f64 / per_ms / frames;
        let by = |sums: &HashMap<&'static str, u64>| {
            let mut all: Vec<(&&str, &u64)> =
                sums.iter().filter(|(_, t)| ms(**t) >= 0.05).collect();
            all.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let all: Vec<String> = all
                .iter()
                .map(|(k, t)| format!("{k} {:.1}", ms(**t)))
                .collect();
            if all.is_empty() {
                "none".to_owned()
            } else {
                all.join(", ")
            }
        };
        let ours: u64 = self.ours.values().sum();
        let waiting: u64 = self.waiting.values().sum();
        let late: u64 = self.late.values().sum();
        let mut lines = vec![format!(
            "the card's own timeline per frame (VICTORY_GPU_TIMELINE, {} frames): {:.1} ms from the end of one frame's work \
             to the next's; the card working {:.1} ms ({:.0}%): the title's lists {:.1} ms (with our preludes), ours {:.1} ms \
             ({}); idle {:.1} ms: {:.1} with nothing sent yet, by what was sent next ({}), {:.1} sent and not begun, by what \
             it stood behind ({}); {:.1} batches, the longest {:.1} ms; {:.1} batches not stamped (no stamps free), {} never read",
            self.frames,
            ms(self.window),
            ms(self.busy),
            if self.window > 0 {
                100.0 * self.busy as f64 / self.window as f64
            } else {
                0.0
            },
            ms(self.title),
            ms(ours),
            by(&self.ours),
            ms(waiting + late),
            ms(waiting),
            by(&self.waiting),
            ms(late),
            by(&self.late),
            self.batches as f64 / frames,
            self.longest as f64 / per_ms,
            self.skipped as f64 / frames,
            self.lost
        )];
        let mut passes: Vec<(&Key, &Pass)> = self.passes.iter().collect();
        passes.sort_by(|a, b| {
            b.1.ticks
                .cmp(&a.1.ticks)
                .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
        });
        lines.push(format!(
            "the card's {} longest passes per frame, by its own time (VICTORY_GPU_TIMELINE):",
            top.min(passes.len())
        ));
        for (i, (key, pass)) in passes.iter().take(top).enumerate() {
            lines.push(format!(
                "  {}. {:.2} ms in {:.1} runs, the longest {:.2} ms: {key}",
                i + 1,
                ms(pass.ticks),
                pass.runs as f64 / frames,
                pass.longest as f64 / per_ms
            ));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(
        kind: &'static str,
        behind: Option<&'static str>,
        sent: u64,
        stamps: &[u64],
        parts: &[Key],
    ) -> Batch {
        Batch {
            kind,
            behind,
            sent,
            stamps: stamps.to_vec(),
            parts: parts.to_vec(),
        }
    }

    #[test]
    fn idle_stretches_go_to_what_came_next() {
        let pass: Arc<str> = Arc::from("[vs 1, ps 2]");
        let mut sums = Sums::default();
        let mut last = 0;
        let batches = vec![
            // Out of order: sorted by start.
            batch(
                "title submissions",
                Some("a present"),
                350,
                &[450, 500],
                &[Key::Ours("present")],
            ),
            batch(
                "title submissions",
                None,
                50,
                &[100, 150, 200],
                &[Key::Ours("card steps"), Key::Title(pass.clone())],
            ),
            // Sent 50 after the card ran dry, begun 50 after that.
            batch(
                "copy-back fetches",
                None,
                250,
                &[300, 400],
                &[Key::Ours("fetch")],
            ),
        ];
        let text = sums.frame(&mut last, batches, Some((7, 1.0))).unwrap();
        assert_eq!(last, 500);
        assert_eq!(
            (
                sums.frames,
                sums.window,
                sums.busy,
                sums.title,
                sums.batches,
                sums.longest
            ),
            (1, 400, 250, 50, 3, 100)
        );
        assert_eq!(sums.waiting.get("copy-back fetches"), Some(&50));
        assert_eq!(sums.waiting.get("title submissions"), Some(&0));
        assert_eq!(sums.late.get(HAND_OVER), Some(&50));
        // Sent before the card got to it: all of its wait is the queue's.
        assert_eq!(sums.late.get("a present"), Some(&50));
        assert_eq!(sums.ours.get("card steps"), Some(&50));
        assert_eq!(
            sums.passes.get(&Key::Title(pass)),
            Some(&Pass {
                ticks: 50,
                runs: 1,
                longest: 50
            })
        );
        assert!(text.starts_with("frame 7: 400.000 ms"), "{text}");
        assert!(text.contains("  +200.000 .. +300.000 ms  copy-back fetches (100.000 ms), sent at +150.000; the card idle 100.000"), "{text}");
    }

    #[test]
    fn the_next_frame_counts_from_the_last_end_and_overlaps_once() {
        let mut sums = Sums::default();
        let mut last = 1000;
        let batches = vec![
            batch("a", None, 0, &[900, 1100], &[Key::Ours("x")]),
            batch("b", None, 0, &[1200, 1300], &[Key::Ours("y")]),
        ];
        assert!(sums.frame(&mut last, batches, None).is_none());
        // The part before 1000 was the frame before's.
        assert_eq!((sums.window, sums.busy, last), (300, 200, 1300));
        assert_eq!(sums.late.get(HAND_OVER), Some(&100));
        // Never written, or mismatched: left out.
        let bad = vec![
            batch("c", None, 0, &[0, 5], &[Key::Ours("z")]),
            batch("d", None, 0, &[1400, 1500], &[]),
        ];
        assert!(sums.frame(&mut last, bad, None).is_none());
        assert_eq!((sums.frames, last), (1, 1300));
    }

    #[test]
    fn lines_name_the_longest_passes_first() {
        let mut sums = Sums::default();
        let mut last = 0;
        let a: Arc<str> = Arc::from("a");
        let b: Arc<str> = Arc::from("b");
        sums.frame(
            &mut last,
            vec![batch(
                "title submissions",
                None,
                0,
                &[10, 20, 50, 51],
                &[Key::Title(a), Key::Title(b), Key::Ours("compare")],
            )],
            None,
        );
        let lines = sums.lines(1.0, 2);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(
            lines[0].contains("the card working 41.0 ms (100%)"),
            "{}",
            lines[0]
        );
        assert!(
            lines[2].ends_with("title list, first pipeline b"),
            "{}",
            lines[2]
        );
        assert!(
            lines[3].ends_with("title list, first pipeline a"),
            "{}",
            lines[3]
        );
        assert_eq!(Sums::default().lines(1.0, 10).len(), 1);
    }
}
