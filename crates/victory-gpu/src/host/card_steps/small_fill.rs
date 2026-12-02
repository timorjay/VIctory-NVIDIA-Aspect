//! Small fills of upload memory done on the card ahead of a copy at its place
//! in the same submission (`VICTORY_SMALL_FILL_ON_CARD=1`; off by default;
//! with `VICTORY_AB` naming it, on and off while the title runs; only with
//! the steps on the card, [`super::stage`], and the relay's second stage).
//!
//! What waits now. A fill that reads title memory the flights in the air
//! declared they write is taken to the card ([`super::plan`]): our list, in
//! front of the submission's lists and behind every flight on the one
//! drawing queue, copies the bytes out of the host copy the flights write
//! them through. Where a copy at its place in the submission (`place`)
//! writes what a taken step reads, the whole plan is refused
//! ([`BEHIND_PLACED`]) wherever the copy stands, and the submission stands
//! until those flights have landed. At the test spot (run
//! check-slowcalls-20261202-043137) that was every wait for flights left: 4
//! in the run, fills of 0x2e0 and 0x190 bytes, 8.5, 9.2, 32.8 and 30.0 ms,
//! the submitting thread standing; none of them a fill behind a copy that
//! wrote all of it (the frame line of `VICTORY_FORWARD_PLACED`, "fills of
//! upload memory waited for", said 0.00 of both kinds). In the player's
//! session of 1 Dec the same refusal named every fill waited for (689 frame
//! lines, 0x20 bytes in 552 of them).
//!
//! Now: where taken steps meet a copy at its place, the plan goes on if
//! every taken step in the copy's way stands ahead of it in the submission's
//! steps and is a fill of at most `VICTORY_SMALL_FILL_ON_CARD_BYTES` (4096)
//! bytes, the copy's place is one title memory is not given at submission
//! (flights may write its source or its destination: `Placed::waits` says
//! `ForReaders`), no step left on the CPU and no other copy at its place
//! reads its destination ([`reads_title`]), and no refresh of another host
//! copy than its destination's meets it ([`apart`]). That copy is kept off
//! title memory at submission even if the flights land before its step is
//! prepared (`Taken::steps` names it, and `run_deferred` does not count it
//! `free`), as the plan saw it. So the only things that see its destination
//! during the submission are the card's work in the queue's order: what
//! stands ahead of it sees what was there, what stands behind it its bytes.
//!
//! The same hole stood open for copies at their place the plan does not let
//! through: one that flights may write (title memory not given it at
//! submission) and a second, free one behind it that copies the first's
//! destination out of title memory, without its bytes, for a step on the CPU
//! to read. `VICTORY_PLACED_WAITS` refused only where its source is taken
//! on the CPU for the list (`cpu`). With this switch on, any copy at its
//! place counts as reading its source on the CPU, and that check runs
//! whatever `VICTORY_PLACED_WAITS` says. Without it,
//! `VICTORY_PLACED_READS_TITLE` does the same in that check and in
//! `place::read_by`, the look without steps on the card (`place::reads_title`).
//!
//! Why the bytes the card reads are the ones the CPU would have read after
//! the wait. After the wait the CPU does the steps in order: the fill, ahead
//! of the copy, reads title memory as the landings left it, before the copy
//! is put there. On the card our list reads the host copy that every flight
//! writing those bytes writes them through ([`super::holder`]: refused where
//! two host copies, a read-back or a value written behind a flight write
//! them, or no one host copy holds all of them), behind those flights on
//! the same queue, after a refresh step that brings the title's own bytes;
//! that is the argument every fill done on the card rests on. What this adds
//! is the copy at its place: it writes its destination host copy on the
//! card at its place in its list, after our list, which stands in front of
//! every list; and title memory does not get its bytes during the
//! submission's preparing, so no refresh or send carries them to the card
//! ahead of our list. Nothing else of the submission writes the fill's bytes
//! before it: a step left on the CPU that writes what a taken one reads is
//! taken with it, and a taken copy in the copy's way refuses here. A taken
//! step behind the copy in its way (a fill that should read the copy's
//! bytes) refuses as before: on the card in front of the lists it would read
//! them before the copy ran. Those are what `VICTORY_FORWARD_PLACED` gives
//! the copy's bytes where they are known at submission (left out of the plan
//! with it on): 94 % of the fills waited for in the player's session.
//!
//! What differs from the wait: title memory gets the copy's bytes when the
//! submission lands, not at submission (later submissions that read them
//! find them declared and wait, or take them to the card), as for every
//! submission with such a copy that does not wait for the flights.
//!
//! Counted on a frame line after the steps' (`steps done on the card`):
//! submissions not held for it, the fills and their bytes; and, with the
//! switch on, every submission the plan still refused, by why (each waits
//! for the flights; they are the waits left).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{BEHIND_PLACED, Does, reads_on_cpu};

/// See the file.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_SMALL_FILL_ON_CARD")
}

/// The most bytes a fill taken ahead of a copy at its place reads
/// (`VICTORY_SMALL_FILL_ON_CARD_BYTES`, 4096; read once).
fn most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_SMALL_FILL_ON_CARD_BYTES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4096)
    })
}

/// Why a copy at its place still refuses the plan with the switch on.
const BEHIND: &str = "a step done on the card stands behind a copy at its place and reads or writes its bytes";
const NOT_SMALL: &str = "a step done on the card ahead of a copy at its place, in its way, is not a small fill (VICTORY_SMALL_FILL_ON_CARD)";
const FREE: &str = "a copy at its place that title memory takes at submission meets a fill done on the card";
const CPU_READ: &str = "a step left on the CPU, or another copy at its place, reads what a copy at its place writes, a small fill done on the card ahead of it";
const ELSEWHERE: &str = "a refresh of another host copy reads what a copy at its place writes, a small fill done on the card ahead of it";

/// For one plan ([`super::plan_in`]): the most bytes of a fill let through
/// (`None`: the switch is off), whether copies at their place read title
/// memory ([`reads_title`]), and what was let through, by place among the
/// plan's steps.
#[derive(Default)]
pub(super) struct Small {
    most: Option<usize>,
    /// With this switch or `VICTORY_PLACED_READS_TITLE`
    /// (`place::reads_title`).
    title: bool,
    /// The fills in the way of a copy let through (a fill may be named for
    /// two copies).
    fills: Vec<usize>,
    /// The copies at their place let through.
    placed: Vec<usize>,
}

impl Small {
    /// As the switches say now.
    pub(super) fn asked() -> Small {
        let on = on();
        Small {
            most: on.then(most),
            title: on || super::super::place::reads_title(),
            ..Small::default()
        }
    }

    /// The copies at their place let through, by place among the plan's
    /// steps: title memory is not given them at submission.
    pub(super) fn placed(&self) -> impl Iterator<Item = usize> + '_ {
        self.placed.iter().copied()
    }

    /// Whether the switch is on for this plan.
    pub(super) fn on(&self) -> bool {
        self.most.is_some()
    }
}

/// Whether `d`, left on the CPU, may read title memory in `range` at
/// submission: as [`reads_on_cpu`] says, and with this switch or
/// `VICTORY_PLACED_READS_TITLE` on also a copy at its place whatever it says
/// of its source. Such a copy that is free at its step (no flight in the air
/// writes its source or destination then, which a landing after the plan
/// can make so) copies its source out of title memory into title memory
/// (`Placed::prepare`), and what it puts there is read on the CPU by the
/// steps behind it: a chain through it is a read of `range` on the CPU.
pub(super) fn reads_title(small: &Small, d: &Does, range: (usize, usize)) -> bool {
    reads_on_cpu(d, range) || small.title && matches!(*d, Does::Placed { src, len, .. } if src < range.1 && range.0 < src + len)
}

/// After the plan, for the copies let through: whether a refresh in the
/// submission brings another host copy than the destination's
/// (`shadow_of`: by address, of the copy at that place) up to date over
/// what one writes. It would read title memory without the copy's bytes
/// (kept off it at submission) where the wait gave them; refused.
pub(super) fn apart(small: &Small, does: &[Does], shadow_of: impl Fn(usize) -> Option<usize>) -> Result<(), &'static str> {
    for &p in &small.placed {
        let Does::Placed { dst, len, .. } = does[p] else {
            continue;
        };
        let shadow = shadow_of(p).ok_or(ELSEWHERE)?;
        if super::elsewhere(does, shadow, dst, dst + len) {
            return Err(ELSEWHERE);
        }
    }
    Ok(())
}

/// The copy at its place `p` of `does` meets what `taken` takes to the card;
/// `found` is the first taken step behind it in its way, `in_the_way` says
/// which steps are. `Ok`: the plan goes on, and `small` notes the copy and
/// the fills ahead of it; else why not ([`BEHIND_PLACED`] with the switch
/// off, as before).
pub(super) fn let_through(
    small: &mut Small,
    does: &[Does],
    taken: &[bool],
    p: usize,
    found: Option<usize>,
    in_the_way: impl Fn(usize) -> bool,
) -> Result<(), &'static str> {
    let Some(most) = small.most else {
        return Err(BEHIND_PLACED);
    };
    if found.is_some() {
        return Err(BEHIND);
    }
    let Does::Placed { dst, len, readers: true, .. } = does[p] else {
        return Err(FREE);
    };
    let ahead: Vec<usize> = (0..p).filter(|&i| taken[i] && in_the_way(i)).collect();
    if ahead.iter().any(|&i| !matches!(does[i], Does::Fill { len, .. } if len <= most)) {
        return Err(NOT_SMALL);
    }
    let to = (dst, dst + len);
    let seen: &Small = small;
    if does.iter().enumerate().any(|(i, d)| i != p && !taken[i] && reads_title(seen, d, to)) {
        return Err(CPU_READ);
    }
    small.fills.extend(ahead);
    small.placed.push(p);
    Ok(())
}

/// Since the last frame line: submissions not held for flights by it, the
/// fills let through, their bytes.
static DONE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame line, with the switch on: the plans refused (each
/// submission waits for the flights), by why.
static FELL_BACK: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// The fills `small` let through, each once, and their bytes.
fn counted(small: &Small, does: &[Does]) -> (usize, usize) {
    let mut fills = small.fills.clone();
    fills.sort_unstable();
    fills.dedup();
    let bytes = fills
        .iter()
        .map(|&i| match does[i] {
            Does::Fill { len, .. } => len,
            _ => 0,
        })
        .sum();
    (fills.len(), bytes)
}

/// The plan of `does` that `small` let through was taken to the card.
pub(super) fn done(small: &Small, does: &[Does]) {
    if small.placed.is_empty() {
        return;
    }
    let (fills, bytes) = counted(small, does);
    DONE[0].fetch_add(1, Ordering::Relaxed);
    DONE[1].fetch_add(fills as u64, Ordering::Relaxed);
    DONE[2].fetch_add(bytes as u64, Ordering::Relaxed);
}

/// The steps on the card were refused for `why`: the submission waits.
pub(super) fn fell_back(why: &'static str) {
    if !on() {
        return;
    }
    let mut all = FELL_BACK.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|e| e.0 == why) {
        Some(e) => e.1 += 1,
        None => all.push((why, 1)),
    }
}

/// For the frame line.
pub(super) fn log(frames: f64) {
    let [n, fills, bytes] = std::array::from_fn(|i| DONE[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut fell = std::mem::take(&mut *FELL_BACK.lock().unwrap_or_else(|e| e.into_inner()));
    if n == 0.0 && fell.is_empty() {
        return;
    }
    let held: u64 = fell.iter().map(|e| e.1).sum();
    fell.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
    let why: Vec<String> = fell.iter().take(6).map(|(why, k)| format!("{:.2} {why}", *k as f64 / frames)).collect();
    tracing::info!(
        "small fills of upload memory done on the card ahead of a copy at its place, per frame (VICTORY_SMALL_FILL_ON_CARD={}, \
         at most {} bytes): {n:.2} submissions not held for flights, {fills:.2} fills, {:.2} KB; plans of steps on the card \
         still refused (the submission waits) {:.2}: {}",
        u8::from(on()),
        most(),
        bytes / 1024.0,
        held as f64 / frames,
        if why.is_empty() { "none".into() } else { why.join("; ") },
    );
}

#[cfg(test)]
mod tests {
    use super::super::plan_in;
    use super::*;

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: true }
    }

    fn placed(dst: usize, src: usize, len: usize, readers: bool) -> Does {
        Does::Placed { dst, src, len, cpu: false, asked: false, readers }
    }

    /// This switch on at `most` bytes (copies at their place read title
    /// memory with it, as [`Small::asked`] has it).
    fn with(most: usize) -> Small {
        Small {
            most: Some(most),
            title: true,
            ..Small::default()
        }
    }

    /// `VICTORY_PLACED_READS_TITLE` alone.
    fn titled() -> Small {
        Small {
            title: true,
            ..Small::default()
        }
    }

    /// What `does` plans to with the switch at `most` bytes, and the copies
    /// let through.
    fn planned(does: &[Does], most: usize) -> (Result<Vec<(usize, u32)>, &'static str>, Vec<usize>) {
        let mut small = with(most);
        let chosen = plan_in(does, 2, false, &mut small, &mut None);
        (chosen, small.placed)
    }

    /// A small fill ahead of the copy that writes its bytes goes to the card;
    /// off, or behind the copy, it waits as before.
    #[test]
    fn a_small_fill_ahead_of_a_copy_at_its_place_is_let_through() {
        let copy = placed(2000, 3000, 64, true);
        assert_eq!(planned(&[fill(2032, 64, true), copy], 4096), (Ok(vec![(0, 0)]), vec![1]));
        assert_eq!(plan_in(&[fill(2032, 64, true), copy], 2, false, &mut Small::default(), &mut None), Err(BEHIND_PLACED));
        assert_eq!(planned(&[copy, fill(2032, 64, true)], 4096).0, Err(BEHIND));
        // Ahead and behind: the one behind refuses.
        assert_eq!(planned(&[fill(2000, 8, true), copy, fill(2000, 8, true)], 4096).0, Err(BEHIND));
        // Too big, or a copy in its way.
        assert_eq!(planned(&[fill(2032, 64, true), copy], 63).0, Err(NOT_SMALL));
        let taken_copy = Does::Copy { dst: 3010, src: 9000, len: 8, asked: true };
        assert_eq!(planned(&[taken_copy, copy], 4096).0, Err(NOT_SMALL));
        // A copy whose bytes title memory takes at submission.
        assert_eq!(planned(&[fill(2032, 64, true), placed(2000, 3000, 64, false)], 4096).0, Err(FREE));
        // A step left on the CPU reads its destination, ahead or behind.
        let stuck = Does::Fill { src: 2010, len: 4, asked: false, to: false };
        assert_eq!(planned(&[fill(2032, 64, true), copy, stuck], 4096).0, Err(CPU_READ));
        assert_eq!(planned(&[stuck, fill(2032, 64, true), copy], 4096).0, Err(CPU_READ));
        // A fill apart from the copy changes nothing.
        assert_eq!(planned(&[fill(9000, 64, true), copy], 4096), (Ok(vec![(0, 0)]), vec![]));
    }

    /// (Found by the random walk below.) A copy at its place that flights may
    /// write is kept off title memory at submission; a free copy behind it
    /// copies its destination out of title memory without its bytes, and a
    /// step on the CPU reads that. With the switch on the plan refuses, so
    /// the submission waits; with it off, as before.
    #[test]
    fn a_free_copy_reading_a_kept_one_is_a_read_on_the_cpu() {
        let does = [
            placed(0, 38, 4, true),
            placed(26, 0, 6, false),
            fill(26, 7, false),
            fill(12, 6, true),
        ];
        assert_eq!(planned(&does, 6).0, Err(super::super::PLACED_WAITS));
        assert_eq!(plan_in(&does, 2, false, &mut Small::default(), &mut None), Ok(vec![(3, 0)]));
        // The second copy may read it whatever the flights say of it.
        let mut does = does;
        does[1] = placed(26, 0, 6, true);
        assert_eq!(planned(&does, 6).0, Err(super::super::PLACED_WAITS));
        // Reading elsewhere, nothing in the way.
        does[1] = placed(26, 4, 6, false);
        assert_eq!(planned(&does, 6), (Ok(vec![(3, 0)]), vec![]));
    }

    /// The same shape with `VICTORY_PLACED_READS_TITLE` alone: the plan
    /// refuses (the submission waits), with copies at their place in the
    /// lists' order or not; off, planned as before.
    #[test]
    fn a_free_copy_reading_a_kept_one_waits_with_placed_reads_title() {
        let does = [
            placed(0, 38, 4, true),
            placed(26, 0, 6, false),
            fill(26, 7, false),
            fill(12, 6, true),
        ];
        for by_order in [false, true] {
            assert_eq!(plan_in(&does, 2, by_order, &mut titled(), &mut None), Err(super::super::PLACED_WAITS));
            assert_eq!(plan_in(&does, 2, by_order, &mut Small::default(), &mut None), Ok(vec![(3, 0)]));
        }
        // Nothing let through, and nothing to let through: it is not this
        // file's switch.
        let mut small = titled();
        let copy = placed(2000, 3000, 64, true);
        assert_eq!(plan_in(&[fill(2032, 64, true), copy], 2, false, &mut small, &mut None), Err(BEHIND_PLACED));
        assert!(small.placed.is_empty());
    }

    /// A copy let through: another copy at its place that reads what it
    /// writes, ahead of it or behind, refuses; so does a refresh of another
    /// host copy over it, and only of another.
    #[test]
    fn what_could_see_a_copy_let_through_without_its_bytes_refuses() {
        let copy = placed(2000, 3000, 64, true);
        for other in [placed(5000, 2010, 8, false), placed(5000, 2010, 8, true)] {
            assert_eq!(planned(&[fill(2032, 64, true), copy, other], 4096).0, Err(CPU_READ));
            assert_eq!(planned(&[other, fill(2032, 64, true), copy], 4096).0, Err(CPU_READ));
        }
        let mut small = with(4096);
        let refresh = |shadow| Does::Refresh { shadow, from: 1990, to: 2001 };
        let does = [fill(2032, 64, true), copy, refresh(8)];
        assert_eq!(plan_in(&does, 2, false, &mut small, &mut None), Ok(vec![(0, 0)]));
        assert_eq!(apart(&small, &does, |p| (p == 1).then_some(7)), Err(ELSEWHERE));
        assert_eq!(apart(&small, &does, |_| None), Err(ELSEWHERE));
        let does = [fill(2032, 64, true), copy, refresh(7), Does::Refresh { shadow: 8, from: 2064, to: 3000 }];
        let mut small = with(4096);
        assert_eq!(plan_in(&does, 2, false, &mut small, &mut None), Ok(vec![(0, 0)]));
        assert_eq!(apart(&small, &does, |_| Some(7)), Ok(()));
    }

    /// Counted once per fill, whatever the copies it stands ahead of.
    #[test]
    fn fills_ahead_of_two_copies_count_once() {
        let mut small = with(4096);
        let does = [fill(2000, 64, true), placed(2000, 1, 8, true), placed(2040, 1, 8, true)];
        assert_eq!(plan_in(&does, 2, false, &mut small, &mut None), Ok(vec![(0, 0)]));
        assert_eq!(small.placed, [1, 2]);
        assert_eq!(counted(&small, &does), (1, 64));
    }

    /// Whatever the steps, a plan the switch lets through gives every fill
    /// taken to the card the bytes it would have read after the wait, with
    /// every step done in order on the CPU (the copies at their place among
    /// them); the CPU's steps read what they would have too.
    #[test]
    fn fills_let_through_read_what_the_wait_would_have_given() {
        let mut seed = 4242u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut through, mut refused) = (0, 0);
        for _ in 0..60_000 {
            let does: Vec<Does> = (0..2 + random(7))
                .map(|_| {
                    let (at, other, len) = (random(40) as usize, random(40) as usize, 1 + random(8) as usize);
                    match random(10) {
                        0..4 => fill(at, len, random(2) == 0),
                        4..7 => placed(at, other, len, random(4) != 0),
                        7..9 => Does::Copy { dst: at, src: other, len, asked: random(4) == 0 },
                        _ => Does::Fill { src: at, len, asked: false, to: false },
                    }
                })
                .collect();
            let mut small = with(6);
            let Ok(chosen) = plan_in(&does, 2, false, &mut small, &mut None) else {
                refused += 1;
                continue;
            };
            if chosen.is_empty() {
                // Nothing on the card: the submission waits as before.
                continue;
            }
            through += usize::from(!small.placed.is_empty());
            let start: Vec<u32> = (0..60).collect();
            // After the wait: every step in order, the copies at their place
            // in title memory too.
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Copy { src, len, .. } | Does::Fill { src, len, .. } | Does::Placed { src, len, .. } => (src, src + len),
                    _ => (0, 0),
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } | Does::Placed { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            // Without it: the CPU's steps, with title memory given the copies
            // at their place that are free at their step, out of title memory:
            // those flights never wrote, and (`landed`: the flights landed
            // between the plan and the steps) those they did, but never one
            // let through. Then the card's, in front of the lists.
            let landed = random(2) == 0;
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            let mut cpu = start.clone();
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                match *d {
                    Does::Copy { dst, src, len, .. } => {
                        assert_eq!(cpu[src..src + len], wanted[i][..], "step {i} of {does:?}");
                        cpu.copy_within(src..src + len, dst);
                    }
                    Does::Fill { src, len, .. } => assert_eq!(cpu[src..src + len], wanted[i][..], "step {i} of {does:?}"),
                    Does::Placed { dst, src, len, readers, .. } => {
                        assert!(readers || !small.placed.contains(&i));
                        if !readers || landed && !small.placed.contains(&i) {
                            cpu.copy_within(src..src + len, dst);
                        }
                    }
                    _ => {}
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let before = card.clone();
                for &(i, _) in chosen.iter().filter(|c| c.1 == level) {
                    let (src, dst, len) = match does[i] {
                        Does::Copy { dst, src, len, .. } => (src, Some(dst), len),
                        Does::Fill { src, len, .. } => (src, None, len),
                        _ => unreachable!("only copies and fills are taken"),
                    };
                    assert_eq!(before[src..src + len], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if let Some(dst) = dst {
                        card[dst..dst + len].copy_from_slice(&before[src..src + len]);
                    }
                }
            }
        }
        assert!(through > 20 && refused > 20, "{through} {refused}");
    }
}
