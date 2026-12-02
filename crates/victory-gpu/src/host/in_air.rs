//! Diagnostics: the flights in the air ([`super::late`]) by the title's queue
//! each came from, and the waits for them that reads of title memory make.
//!
//! The title has several queues (at the test spot one graphics queue and four
//! compute queues), and all of them go to our one drawing queue. A submission
//! whose preparing reads title memory that a flight's shaders declared they
//! write (a fill of upload memory, a title buffer copy, a texture) waits until
//! that flight has landed ([`super::late_blocked`]): at the test spot some
//! 0.04 waits a frame of 10-30 ms each, the "waited for flights, per frame"
//! lines. On the console a queue's work runs after another queue's only
//! where it waited for it: a queue `Wait` for a fence value the other queue
//! signalled after that work, or a wait for a memory value that work wrote at
//! the bottom of the pipe. A read the title makes of memory a flight of a
//! queue it never waited for may write is a race there; on our one queue it
//! waits for the flight.
//!
//! So each flight is recorded here with the title queue that sent it (the
//! queue whose call is sending, [`from_queue`]) and the title memory it
//! declared it writes ([`sent`]), and each title queue keeps what it is
//! ordered after: per queue, the newest of that queue's flights it has waited
//! past (a vector clock). A queue's signal carries the signalling queue's
//! clock ([`signalled`]); a queue passing a wait takes the clock of the
//! signal that met it ([`passed_wait`]), or, for a wait for a memory value,
//! of the newest flight whose bottom-of-pipe write goes to that address
//! ([`passed_value`]). Clocks are taken where the runtime issues the signal
//! or passes the wait (a queue's held signals and waits when it gets to
//! them), after the flights the queue sent before them.
//!
//! For each wait for flights over a read ([`blocked`], [`waited`]), each
//! flight not landed whose declared writes touch the read is one of: the
//! waiting queue's own; of a queue it waited past; of a queue it never waited
//! past; ours or of a queue not known (a present's copy, a submission made by
//! a thread of ours, the waiting submission ours). The frame line ([`line`])
//! sums them by what the waits were for. If the waits are mostly for flights
//! of queues the waiting one never waited past, a change could leave those
//! out of the wait.
//!
//! What is not seen: a title thread that waits for a fence on the CPU and
//! then submits orders its submission after the fence's work too; signals
//! and waits of the line of a thread of ours (`VICTORY_ASYNC_SUBMIT`); a
//! fence reached by a CPU signal. Where a wait's source is not known, the
//! waiting queue's clock is left as it was, so such waits count as never
//! waited past: the line's "passed by neither" says how many there were.
//! Where a fence's or address's history is cut short, a newer signal or
//! write is taken, which counts more flights as waited past, never fewer.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

// Page mapping calls over what flights in the air declared they write.
mod remaps;
pub(crate) use remaps::remapped;

/// Title queues told apart; flights of more count as not known.
const QUEUES: usize = 16;

/// Per title queue (by [`Order::queues`]' place): the number of the newest of
/// its flights that the clock's owner is ordered after (0: none).
type Clock = [u64; QUEUES];

/// Signals kept per fence.
const SIGNALS: usize = 8;

/// Fences, written addresses and flights kept before the oldest are
/// forgotten.
const KEPT: usize = 4096;

/// The individual waits logged in a run.
const LOGGED: u64 = 32;

thread_local! {
    /// The title queue whose work this thread sends to the card now (its
    /// address; 0: none, the work is ours).
    static SENDING: Cell<usize> = const { Cell::new(0) };
}

/// While it lives, what this thread sends to the card is the work of a title
/// queue ([`from_queue`]); the queue before it comes back when it is dropped.
pub(crate) struct Sending(usize);

impl Drop for Sending {
    fn drop(&mut self) {
        SENDING.with(|s| s.set(self.0));
    }
}

/// What this thread sends to the card until the guard is dropped is the work
/// of the title queue at `q` (a live queue: its caller holds what it gave).
pub(crate) fn from_queue(q: usize) -> Sending {
    Sending(SENDING.with(|s| s.replace(q)))
}

/// The title queue this thread sends for now (0: none).
pub(crate) fn current() -> usize {
    SENDING.with(Cell::get)
}

/// A flight sent and not known to have landed.
struct Flown {
    number: u64,
    /// Its title queue's place in [`Order::queues`], if known.
    queue: Option<usize>,
    /// The title memory it declared it writes (address, end), as declared:
    /// not joined, not in order.
    written: Vec<(usize, usize)>,
}

/// How a flight that a read waits for stands to the waiting queue.
const SAME: usize = 0;
const PAST: usize = 1;
const NEVER: usize = 2;
const OURS: usize = 3;
const CLASSES: [&str; 4] = [
    "of its own queue",
    "of a queue it waited past",
    "of a queue it never waited past",
    "ours or of a queue not known",
];

/// A wait as a whole: all its flights of queues never waited past; some;
/// none; no flight found.
const VERDICTS: [&str; 4] = [
    "only for flights of other queues it never waited past",
    "for some such and others",
    "for none such",
    "for no flight found over it",
];

/// The wait that comes next ([`blocked`], [`waited`]).
struct Pending {
    kind: &'static str,
    at: usize,
    len: usize,
    waiting: Option<usize>,
    /// The flights it waits for: number, queue, class.
    flights: Vec<(u64, Option<usize>, usize)>,
}

/// What, from which queue, for whose flight, how it stands.
type Pair = (&'static str, Option<usize>, Option<usize>, usize);

#[derive(Default)]
struct Order {
    /// The title queues seen (address, list type), in the order seen.
    queues: Vec<(usize, u32)>,
    /// Per queue, what it is ordered after.
    clocks: Vec<Clock>,
    /// Per fence, its newest signals by a title queue: value, the queue's
    /// clock then.
    fences: HashMap<usize, VecDeque<(u64, Clock)>>,
    /// Per address a flight writes at the bottom of the pipe, the clock of
    /// the newest such flight's queue after it.
    values: HashMap<usize, Clock>,
    /// Flights in the order sent ([`sent`]).
    flights: VecDeque<Flown>,
    pending: Option<Pending>,
    /// Since the last frame line: waits and microseconds by verdict.
    waits: [(u64, u64); 4],
    /// Waits, flights and microseconds by [`Pair`].
    pairs: HashMap<Pair, (u64, u64, u64)>,
    /// Waits passed: on fences by a queue's signal, by a flight's write, by
    /// neither; on memory values by a flight's write, by none.
    passed: [u64; 5],
    logged: u64,
    remaps: remaps::Remaps,
}

impl Order {
    /// The place of the title queue at `q`, seen first now if new.
    fn index(&mut self, q: usize) -> Option<usize> {
        if q == 0 {
            return None;
        }
        if let Some(i) = self.queues.iter().position(|e| e.0 == q) {
            return Some(i);
        }
        if self.queues.len() == QUEUES {
            return None;
        }
        self.queues.push((q, crate::queue::kind_of(q)));
        self.clocks.push([0; QUEUES]);
        let i = self.queues.len() - 1;
        tracing::info!(queue = format_args!("{q:#x}"), "{}: a title queue, as the waits for flights by queue name it", self.name(Some(i)));
        Some(i)
    }

    fn name(&self, i: Option<usize>) -> String {
        match i.and_then(|i| self.queues.get(i).map(|q| (i, q.1))) {
            Some((i, 0)) => format!("graphics {i}"),
            Some((i, 2)) => format!("compute {i}"),
            Some((i, 3)) => format!("copy {i}"),
            Some((i, kind)) => format!("queue {i} of type {kind}"),
            None => "ours".into(),
        }
    }

    /// The flights not landed (numbered after `finished`).
    fn in_air(&self, finished: u64) -> impl Iterator<Item = &Flown> {
        self.flights.iter().filter(move |f| f.number > finished)
    }
}

static ORDER: Mutex<Option<Order>> = Mutex::new(None);

/// Runs `f` on the record (made at the first use). Nothing under the lock
/// takes another: it is taken last of all.
fn with<T>(f: impl FnOnce(&mut Order) -> T) -> T {
    let mut all = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    f(all.get_or_insert_with(Default::default))
}

/// The newest submission landed ([`super::FINISHED`]).
fn finished() -> u64 {
    super::FINISHED.load(Ordering::Acquire)
}

/// `to` is ordered after what `from` is ordered after too.
fn merge(to: &mut Clock, from: &Clock) {
    for (t, f) in to.iter_mut().zip(from) {
        *t = (*t).max(*f);
    }
}

/// How a flight of `flight` numbered `number` stands to a submission of
/// `waiting` whose queues' clocks are `clocks`.
fn class(clocks: &[Clock], waiting: Option<usize>, flight: Option<usize>, number: u64) -> usize {
    match (flight, waiting) {
        (Some(q), Some(w)) if q == w => SAME,
        (Some(q), Some(w)) if clocks[w][q] >= number => PAST,
        (Some(_), Some(_)) => NEVER,
        _ => OURS,
    }
}

/// A wait's verdict ([`VERDICTS`]) from its flights' classes.
fn verdict(classes: &[usize]) -> usize {
    if classes.is_empty() {
        3
    } else if classes.iter().all(|&c| c == NEVER) {
        0
    } else if classes.contains(&NEVER) {
        1
    } else {
        2
    }
}

/// Submission `number` was sent and not waited for: its shaders may write
/// the ranges of `back` and its texture read-backs `textures`; `writes` are
/// its bottom-of-pipe writes. From the queue this thread sends for.
pub(super) fn sent(number: u64, back: &[super::Declared], textures: &[(usize, usize)], writes: &[(usize, crate::queue::Written, usize)]) {
    let mut written = Vec::with_capacity(textures.len() + back.iter().map(|b| b.1.len()).sum::<usize>());
    for (_, ranges) in back {
        written.extend_from_slice(ranges);
    }
    written.extend_from_slice(textures);
    let (q, finished) = (current(), finished());
    with(|o| {
        let queue = o.index(q);
        if let Some(i) = queue {
            o.clocks[i][i] = number;
            let clock = o.clocks[i];
            if o.values.len() >= KEPT {
                o.values.clear();
            }
            for &(at, _, _) in writes {
                o.values.insert(at, clock);
            }
        }
        while o.flights.front().is_some_and(|f| f.number <= finished) || o.flights.len() >= KEPT {
            o.flights.pop_front();
        }
        o.flights.push_back(Flown { number, queue, written });
    });
}

/// The title queue at `q` signals `fence` with `value`, behind what it sent
/// before.
pub(crate) fn signalled(q: usize, fence: usize, value: u64) {
    with(|o| {
        let Some(i) = o.index(q) else {
            return;
        };
        let clock = o.clocks[i];
        if o.fences.len() >= KEPT && !o.fences.contains_key(&fence) {
            o.fences.clear();
        }
        let signals = o.fences.entry(fence).or_default();
        if signals.len() == SIGNALS {
            signals.pop_front();
        }
        signals.push_back((value, clock));
    });
}

/// The title queue at `q` passes its wait for `fence` to reach `value` (it
/// has).
pub(crate) fn passed_wait(q: usize, fence: usize, value: u64) {
    // (Where the fence's value lives: a bottom-of-pipe write may set it.)
    let address = crate::fence::gpu_address(fence as crate::object::This) as usize;
    with(|o| {
        let Some(i) = o.index(q) else {
            return;
        };
        let by_signal = o.fences.get(&fence).and_then(|s| s.iter().find(|s| s.0 >= value)).map(|s| s.1);
        let (clock, how) = match by_signal {
            Some(clock) => (Some(clock), 0),
            None => match o.values.get(&address) {
                Some(clock) => (Some(*clock), 1),
                None => (None, 2),
            },
        };
        o.passed[how] += 1;
        if let Some(clock) = clock {
            merge(&mut o.clocks[i], &clock);
        }
    });
}

/// The title queue at `q` passes a wait for a memory value at `address` (it
/// is met).
pub(crate) fn passed_value(q: usize, address: usize) {
    with(|o| {
        let Some(i) = o.index(q) else {
            return;
        };
        match o.values.get(&address).copied() {
            Some(clock) => {
                o.passed[3] += 1;
                merge(&mut o.clocks[i], &clock);
            }
            None => o.passed[4] += 1,
        }
    });
}

/// The submission being prepared waits for flights next, for a read of
/// `len` bytes at `at` (`kind`, as the blame lines name it): the flights not
/// landed whose declared writes touch it, and how each stands to the queue
/// this thread sends for.
pub(super) fn blocked(kind: &'static str, at: usize, len: usize) {
    let (w, finished) = (current(), finished());
    let end = at.saturating_add(len.max(1));
    with(|o| {
        let waiting = o.index(w);
        let flights: Vec<(u64, Option<usize>, usize)> = o
            .in_air(finished)
            .filter(|f| f.written.iter().any(|r| r.0 < end && at < r.1))
            .map(|f| (f.number, f.queue, class(&o.clocks, waiting, f.queue, f.number)))
            .collect();
        o.pending = Some(Pending { kind, at, len, waiting, flights });
    });
}

/// The wait for what [`blocked`] named last (`kind` at `at`) took `us`.
pub(super) fn waited(kind: &'static str, at: usize, us: u64) {
    with(|o| {
        if !o.pending.as_ref().is_some_and(|p| p.kind == kind && p.at == at) {
            return;
        }
        let Some(p) = o.pending.take() else {
            return;
        };
        let v = verdict(&p.flights.iter().map(|f| f.2).collect::<Vec<usize>>());
        o.waits[v].0 += 1;
        o.waits[v].1 += us;
        let mut pairs: Vec<(Option<usize>, usize)> = p.flights.iter().map(|f| (f.1, f.2)).collect();
        pairs.sort_unstable();
        pairs.dedup();
        for (q, c) in pairs {
            let flights = p.flights.iter().filter(|f| f.1 == q && f.2 == c).count() as u64;
            let e = o.pairs.entry((p.kind, p.waiting, q, c)).or_default();
            *e = (e.0 + 1, e.1 + flights, e.2 + us);
        }
        if o.logged < LOGGED {
            o.logged += 1;
            let flights: Vec<String> =
                p.flights.iter().map(|&(n, q, c)| format!("{n} of {} ({})", o.name(q), CLASSES[c])).collect();
            tracing::info!(
                "a wait for flights over title memory read: {} {:#x}+{:#x} of {}, {:.1} ms, {}; flights not landed over it: {}",
                p.kind,
                p.at,
                p.len,
                o.name(p.waiting),
                us as f64 / 1e3,
                VERDICTS[v],
                if flights.is_empty() { "none".into() } else { flights.join(", ") },
            );
        }
    });
}

/// For the frame-rate line: the waits for flights over reads by queue, and
/// the queues' waits passed; then the page mapping calls over flights.
pub(super) fn line(frames: f64) {
    with(|o| {
        let waits = std::mem::take(&mut o.waits);
        let passed = std::mem::take(&mut o.passed);
        let mut pairs: Vec<(Pair, (u64, u64, u64))> = std::mem::take(&mut o.pairs).into_iter().collect();
        if waits.iter().any(|w| w.0 > 0) || passed.iter().any(|&p| p > 0) {
            pairs.sort_unstable_by_key(|p| std::cmp::Reverse(p.1.2));
            let per = |n: u64| n as f64 / frames;
            let ms = |us: u64| us as f64 / 1e3 / frames;
            let verdicts: Vec<String> =
                waits.iter().zip(VERDICTS).map(|(w, name)| format!("{name} {:.3} ({:.2} ms)", per(w.0), ms(w.1))).collect();
            let pairs: Vec<String> = pairs
                .iter()
                .take(8)
                .map(|((kind, w, q, c), (n, flights, us))| {
                    format!(
                        "{kind}, {} for {} {}: {:.3} waits for {:.3} flights, {:.2} ms",
                        o.name(*w),
                        o.name(*q),
                        CLASSES[*c],
                        per(*n),
                        per(*flights),
                        ms(*us)
                    )
                })
                .collect();
            tracing::info!(
                "waits for flights over title memory read, by the title's queues, per frame: {:.3} waits, {:.2} ms; {}; by what \
                 read, the waiting queue, for whose flights: {}; the queues' waits passed per frame: {:.1} on fences ({:.1} by a \
                 queue's signal, {:.1} by a flight's write, {:.1} by neither), {:.1} on memory values ({:.1} by a flight's write, \
                 {:.1} not)",
                per(waits.iter().map(|w| w.0).sum()),
                ms(waits.iter().map(|w| w.1).sum()),
                verdicts.join(", "),
                if pairs.is_empty() { "none".into() } else { pairs.join("; ") },
                per(passed[0] + passed[1] + passed[2]),
                per(passed[0]),
                per(passed[1]),
                per(passed[2]),
                per(passed[3] + passed[4]),
                per(passed[3]),
                per(passed[4]),
            );
        }
        remaps::line(o, frames);
    });
}

#[cfg(test)]
mod tests {
    use super::{CLASSES, Clock, NEVER, OURS, PAST, QUEUES, SAME, class, merge, verdict};

    /// A queue that waited for a signal made after another queue's flight 7
    /// is ordered after it, and after nothing newer of that queue.
    #[test]
    fn a_wait_orders_after_what_the_signal_came_behind() {
        let mut clocks: Vec<Clock> = vec![[0; QUEUES]; 2];
        // Queue 1 sends flight 7, signals; queue 0 waits for that signal.
        clocks[1][1] = 7;
        let signal = clocks[1];
        merge(&mut clocks[0], &signal);
        assert_eq!(class(&clocks, Some(0), Some(1), 7), PAST);
        assert_eq!(class(&clocks, Some(0), Some(1), 9), NEVER);
        assert_eq!(class(&clocks, Some(0), Some(0), 9), SAME);
        assert_eq!(class(&clocks, None, Some(1), 7), OURS);
        assert_eq!(class(&clocks, Some(0), None, 7), OURS);
        assert_eq!(CLASSES.len(), 4);
    }

    /// Ordered after one queue that was itself ordered after a third: after
    /// the third's flight too.
    #[test]
    fn order_passes_through_a_queue_between() {
        let mut clocks: Vec<Clock> = vec![[0; QUEUES]; 3];
        clocks[2][2] = 4;
        let from_2 = clocks[2];
        merge(&mut clocks[1], &from_2);
        clocks[1][1] = 5;
        let from_1 = clocks[1];
        merge(&mut clocks[0], &from_1);
        assert_eq!(class(&clocks, Some(0), Some(2), 4), PAST);
        assert_eq!(class(&clocks, Some(0), Some(1), 5), PAST);
        assert_eq!(class(&clocks, Some(0), Some(1), 6), NEVER);
    }

    #[test]
    fn a_wait_is_judged_by_all_its_flights() {
        assert_eq!(verdict(&[NEVER, NEVER]), 0);
        assert_eq!(verdict(&[NEVER, SAME]), 1);
        assert_eq!(verdict(&[PAST, SAME, OURS]), 2);
        assert_eq!(verdict(&[]), 3);
    }
}
