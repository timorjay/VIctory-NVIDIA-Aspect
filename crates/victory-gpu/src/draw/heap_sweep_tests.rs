//! [`HeapSweep`]'s two forms over the same slot changes: the spans of a pass
//! are those of every slot's range either way, and turning from one form to
//! the other between (or within) passes loses nothing. After
//! another fork's `heap_sweep_tests.rs` (ubiquitarianism,
//! GPL-3.0).

use super::HEAP_ROUND;
use super::heap_sweep::{HeapSweep, Span};
use std::collections::BTreeMap;
use std::sync::Arc;

const PARTS: u32 = HEAP_ROUND as u32;

/// A copy's address.
fn key(copy: &Arc<u32>) -> usize {
    Arc::as_ptr(copy) as usize
}

/// The end of a pass: how many slots show something, and each copy's span
/// (by the copy's address, in order).
fn spans(sweep: &mut HeapSweep<u32>) -> (u32, Vec<(usize, u64, u64)>) {
    let spans = sweep.spans();
    let mut out: Vec<_> = spans.iter().map(|(copy, from, to)| (key(copy), *from, *to)).collect();
    assert_eq!(out.len(), spans.copies(), "a copy's span given twice");
    out.sort_unstable();
    (spans.views(), out)
}

/// The spans made from every slot's range.
fn oracle(slots: &BTreeMap<u32, Span<u32>>) -> (u32, Vec<(usize, u64, u64)>) {
    let mut joined = BTreeMap::new();
    for (copy, from, to) in slots.values() {
        let span = joined.entry(key(copy)).or_insert((*from, *to));
        (span.0, span.1) = (span.0.min(*from), span.1.max(*to));
    }
    (slots.len() as u32, joined.into_iter().map(|(key, (from, to))| (key, from, to)).collect())
}

fn indexed(sweep: &HeapSweep<u32>) -> bool {
    matches!(sweep, HeapSweep::Indexed(_))
}

/// A fixed sequence of numbers.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

/// Passes as `heap_buffer_pass` makes them (a part forgotten, its slots and
/// written ones set, the spans read), in the legacy form, the indexed form,
/// and one that turns from one to the other at passes' starts and, now and
/// then, within a pass: each gives the spans of every slot's range, pass
/// after pass, with the clears of a whole look between.
#[test]
fn both_forms_give_the_spans_of_every_slot() {
    let copies: Vec<Arc<u32>> = (0..32).map(Arc::new).collect();
    let mut sweeps: [HeapSweep<u32>; 3] = [HeapSweep::new(), HeapSweep::new(), HeapSweep::new()];
    sweeps[1].select(true);
    assert!(!indexed(&sweeps[0]) && indexed(&sweeps[1]));
    let mut slots: BTreeMap<u32, Span<u32>> = BTreeMap::new();
    let mut random = Random(142);
    for pass in 0..320u32 {
        if pass % 61 == 0 {
            slots.clear();
            sweeps.iter_mut().for_each(HeapSweep::clear);
        }
        // At the pass's start, as the pass asks the switch.
        sweeps[2].select(pass % 5 < 2);
        let part = pass % PARTS;
        // Now and then a part forgotten twice before the spans are read.
        let rounds = if pass % 7 == 0 { 2 } else { 1 };
        for round in 0..rounds {
            slots.retain(|slot, _| slot % PARTS != part);
            sweeps.iter_mut().for_each(|sweep| sweep.forget_part(part));
            for turn in 0..160 {
                if round == 0 && turn == 80 && pass % 11 == 3 {
                    // A turn within a pass: what the part has not seen
                    // again is gone in either form.
                    let to = !indexed(&sweeps[2]);
                    sweeps[2].select(to);
                }
                let slot = if turn < 100 { random.below(120) as u32 * PARTS + part } else { random.below(9000) as u32 };
                let range = match random.below(6) {
                    0 => None,
                    // As it was (or nothing, as it was).
                    1 => slots.get(&slot).cloned(),
                    // Wider or narrower in the same copy.
                    2 => slots.get(&slot).map(|(copy, from, to)| (copy.clone(), from.saturating_sub(2), to + 1)),
                    3 => slots.get(&slot).map(|(copy, from, to)| (copy.clone(), *from + 1, (*from + 1).max(to.saturating_sub(3)))),
                    // Few places, so that ends are shared.
                    4 => {
                        let from = random.below(8) as u64 * 16;
                        Some((copies[random.below(copies.len())].clone(), from, from + 16 * random.below(4) as u64))
                    }
                    _ => {
                        let from = random.below(140) as u64;
                        Some((copies[random.below(copies.len())].clone(), from, from + random.below(500) as u64))
                    }
                };
                match &range {
                    Some(range) => slots.insert(slot, range.clone()),
                    None => slots.remove(&slot),
                };
                for sweep in &mut sweeps {
                    sweep.set(slot, range.clone());
                }
            }
        }
        let expected = oracle(&slots);
        for (n, sweep) in sweeps.iter_mut().enumerate() {
            assert_eq!(spans(sweep), expected, "pass {pass}, sweep {n}");
            assert_eq!(spans(sweep), expected, "pass {pass}, sweep {n}, read again");
        }
    }
    slots.clear();
    for sweep in &mut sweeps {
        sweep.clear();
        assert_eq!(spans(sweep), (0, Vec::new()));
    }
    // No copy is held by a form any more.
    assert!(copies.iter().all(|copy| Arc::strong_count(copy) == 1));
}

/// The ends of a copy's span: kept while another range shares them, made
/// again from what is left when the last there goes, and the copy let go
/// with its last slot.
#[test]
fn ends_shared_and_lost() {
    let a = Arc::new(8);
    let b = Arc::new(8); // As much as `a`, and another copy.
    let mut both: [HeapSweep<u32>; 2] = [HeapSweep::new(), HeapSweep::new()];
    both[1].select(true);
    let check = |both: &mut [HeapSweep<u32>; 2], views: u32, mut want: Vec<(usize, u64, u64)>| {
        want.sort_unstable();
        for (n, sweep) in both.iter_mut().enumerate() {
            assert_eq!(spans(sweep), (views, want.clone()), "form {n}");
        }
    };
    let set = |both: &mut [HeapSweep<u32>; 2], slot: u32, range: Option<Span<u32>>| {
        for sweep in both.iter_mut() {
            sweep.set(slot, range.clone());
        }
    };
    for (slot, from, to) in [(0, 10, 67), (16, 10, 55), (32, 13, 67), (7, 11, 51)] {
        set(&mut both, slot, Some((a.clone(), from, to)));
    }
    check(&mut both, 4, vec![(key(&a), 10, 67)]);
    // Both ends shared: as it was.
    set(&mut both, 0, None);
    check(&mut both, 3, vec![(key(&a), 10, 67)]);
    // The last at each end gone or moved in.
    set(&mut both, 16, Some((a.clone(), 12, 60)));
    set(&mut both, 32, None);
    check(&mut both, 2, vec![(key(&a), 11, 60)]);
    // A slot that turns to another copy, in a part looked at again.
    both.iter_mut().for_each(|sweep| sweep.forget_part(0));
    set(&mut both, 16, Some((b.clone(), u64::MAX, u64::MAX)));
    check(&mut both, 2, vec![(key(&a), 11, 51), (key(&b), u64::MAX, u64::MAX)]);
    set(&mut both, 7, None);
    check(&mut both, 1, vec![(key(&b), u64::MAX, u64::MAX)]);
    assert_eq!(Arc::strong_count(&a), 1);
    // A membership let go of, taken again in another part.
    set(&mut both, 999_999, Some((a.clone(), 0, 0)));
    both.iter_mut().for_each(|sweep| sweep.forget_part(0));
    check(&mut both, 1, vec![(key(&a), 0, 0)]);
    assert_eq!(Arc::strong_count(&b), 1);
    both.iter_mut().for_each(HeapSweep::clear);
    assert_eq!(Arc::strong_count(&a), 1);
}

/// A copy that only slots of the forgotten part showed, and that the pass
/// did not find again, is let go of by the end of the pass in either form
/// (`shadow::let_go_idle` asks whether anything but its table holds it).
#[test]
fn a_copy_not_found_again_is_let_go_by_the_pass_end() {
    let (a, b) = (Arc::new(1), Arc::new(2));
    for indexed in [false, true] {
        let mut sweep: HeapSweep<u32> = HeapSweep::new();
        sweep.select(indexed);
        sweep.set(5, Some((a.clone(), 0, 64)));
        sweep.set(5 + PARTS, Some((b.clone(), 0, 64)));
        sweep.set(6, Some((b.clone(), 64, 128)));
        assert_eq!(spans(&mut sweep).0, 3);
        sweep.forget_part(5);
        sweep.set(5 + PARTS, Some((b.clone(), 0, 64)));
        assert_eq!(spans(&mut sweep), (2, vec![(key(&b), 0, 128)]), "indexed {indexed}");
        assert_eq!(Arc::strong_count(&a), 1, "indexed {indexed}");
        assert!(Arc::strong_count(&b) > 1, "indexed {indexed}");
        drop(sweep);
        assert_eq!(Arc::strong_count(&b), 1);
    }
}

/// Turning from one form to the other carries every slot's range over, and
/// the next passes go on from them: with a part left forgotten in the
/// indexed form, what it did not see again does not come back.
#[test]
fn turning_carries_every_range_over() {
    let copies: Vec<Arc<u32>> = (0..5).map(Arc::new).collect();
    let mut slots = BTreeMap::new();
    let mut sweep: HeapSweep<u32> = HeapSweep::new();
    let mut random = Random(7);
    for slot in (0..2000u32).step_by(3) {
        let from = random.below(4096) as u64;
        let range = (copies[random.below(copies.len())].clone(), from, from + 1 + random.below(256) as u64);
        slots.insert(slot, range.clone());
        sweep.set(slot, Some(range));
    }
    let expected = oracle(&slots);
    assert_eq!(spans(&mut sweep), expected);
    sweep.select(true);
    assert_eq!(spans(&mut sweep), expected);
    sweep.select(false);
    assert_eq!(spans(&mut sweep), expected);
    sweep.select(true);
    // Part 3 forgotten; half its slots seen again, one gone; then turned.
    sweep.forget_part(3);
    let part: Vec<u32> = slots.keys().copied().filter(|slot| slot % PARTS == 3).collect();
    for (k, slot) in part.iter().enumerate() {
        if k % 2 == 0 {
            sweep.set(*slot, slots.get(slot).cloned());
        } else {
            slots.remove(slot);
        }
    }
    sweep.set(part[0], None);
    slots.remove(&part[0]);
    sweep.select(false);
    let expected = oracle(&slots);
    assert_eq!(spans(&mut sweep), expected);
    sweep.select(true);
    assert_eq!(spans(&mut sweep), expected);
    drop(sweep);
    slots.clear();
    assert!(copies.iter().all(|copy| Arc::strong_count(copy) == 1));
}

/// The time of a pass's slot changes and spans in each form, 72,000 slots of
/// 4,400 copies, a part and 2 % of the others set again each pass. Run
/// optimized with `--ignored --nocapture`.
#[test]
#[ignore]
fn spans_of_a_pass_in_each_form() {
    const SLOTS: u32 = 72_000;
    let copies: Vec<Arc<u32>> = (0..4400).map(Arc::new).collect();
    let range = |slot: u32| (copies[slot as usize * 7919 % copies.len()].clone(), u64::from(slot), u64::from(slot) + 64);
    let mut both: [HeapSweep<u32>; 2] = [HeapSweep::new(), HeapSweep::new()];
    both[1].select(true);
    for sweep in &mut both {
        for slot in 0..SLOTS {
            sweep.set(slot, Some(range(slot)));
        }
        spans(sweep);
    }
    let mut took = [0.0f64; 2];
    let mut random = Random(3);
    for pass in 0..(4 * PARTS) {
        let part = pass % PARTS;
        let written: Vec<u32> = (0..SLOTS / 50).map(|_| random.below(SLOTS as usize) as u32).collect();
        let mut out = Vec::new();
        for (n, sweep) in both.iter_mut().enumerate() {
            let started = std::time::Instant::now();
            sweep.forget_part(part);
            for slot in (part..SLOTS).step_by(PARTS as usize).chain(written.iter().copied()) {
                sweep.set(slot, Some(range(slot)));
            }
            let (views, bytes) = {
                let spans = sweep.spans();
                (spans.views(), std::hint::black_box(spans.iter().map(|s| s.2 - s.1).sum::<u64>()))
            };
            took[n] += started.elapsed().as_secs_f64() * 1e3;
            out.push((views, bytes));
        }
        assert_eq!(out[0], out[1]);
    }
    let passes = f64::from(4 * PARTS);
    println!("a pass: {:.3} ms from every slot, {:.3} ms kept as slots change", took[0] / passes, took[1] / passes);
}
