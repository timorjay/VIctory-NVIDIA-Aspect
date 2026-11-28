//! The card compare's result area (`CardWork::differs`, one dword per piece
//! compared) as a ring (`VICTORY_RESULT_RING=1`; off by default; also by
//! `VICTORY_AB`).
//!
//! Without it the area is a counter: each plan's results go after the last
//! plan's, and it starts from the beginning only when no plan is out. With
//! the relay a plan is nearly always in the air, so the area only fills, and
//! each time it is half taken the submitting thread lands every flight (a
//! wait for the card, then every flight's copy-back: `card_results_low`,
//! counted by [`settled`]). With it each plan takes the stretch after the
//! newest one's, or from the start when there is more room there, and gives
//! it back once its results are read (`card_done`); flights are landed only
//! when more than three quarters are held.
//!
//! Why no plan reads another's results: every dword of a plan's stretch is
//! written by its compare and read before the stretch is given back, and no
//! two plans out hold the same dword. A range with no room is not compared
//! and is fetched whole, as before. The way the area is used changes only
//! when no plan is out; a flip of the switch while plans are out asks for
//! one landing, so the two ways never share the area.
//!
//! Ported from kylepelham/El1xr cd42d77fc1fc (`result_ring.rs`, after
//! Skyfrye's LooperSalty/AnyXboxX 3f7a8c0434 and 5c5d6c9970). El1xr measured
//! prep -0.47 ms and +0.85 fps (batch 5K, RTX 5090 / Ryzen 9 9950X3D).

// (The switch and the counters are Windows-only, as the host is; the ring
// is plain, so its tests run anywhere.)
#[cfg(all(windows, feature = "diagnostics"))]
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether plans take the area as a ring; see the module.
#[cfg(windows)]
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_RESULT_RING")
}

/// Since the last frame line: settles of flights because the result area
/// was taken (half, or three quarters as a ring), and their microseconds.
#[cfg(all(windows, feature = "diagnostics"))]
static SETTLES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A settle of flights for the result area, that took `took`.
#[cfg(all(windows, feature = "diagnostics"))]
pub(super) fn settled(took: std::time::Duration) {
    SETTLES[0].fetch_add(1, Ordering::Relaxed);
    SETTLES[1].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

/// [`SETTLES`], taken.
#[cfg(all(windows, feature = "diagnostics"))]
pub(super) fn settles() -> [u64; 2] {
    SETTLES.each_ref().map(|n| n.swap(0, Ordering::Relaxed))
}

/// The result area's dwords, as plans take them.
#[derive(Debug)]
pub(super) struct Ring {
    /// The area's dwords.
    size: u32,
    /// Taken as a ring; changed only when no plan is out.
    ring: bool,
    /// As a counter: the dwords taken since the area was last empty. As a
    /// ring: where the next stretch begins if there is room after it.
    head: u32,
    /// As a ring, the stretches of plans out, oldest first: (start, end,
    /// given back).
    out: std::collections::VecDeque<(u32, u32, bool)>,
    /// The dwords of `out` not given back.
    used: u32,
}

impl Ring {
    pub(super) const fn new(size: u32) -> Ring {
        Ring { size, ring: false, head: 0, out: std::collections::VecDeque::new(), used: 0 }
    }

    fn empty(&mut self) {
        self.head = 0;
        self.out.clear();
        self.used = 0;
    }

    /// Where the next plan's results may go: [start, limit). `plans_out`:
    /// the plans out before this one; `want`: [`on`] now, which counts only
    /// when none is out.
    pub(super) fn room(&mut self, plans_out: u32, want: bool) -> (u32, u32) {
        if plans_out == 0 {
            self.ring = want;
            self.empty();
        }
        if !self.ring {
            return (self.head, self.size);
        }
        let Some(&(oldest, _, _)) = self.out.front() else {
            self.head = 0;
            return (0, self.size);
        };
        if self.head > oldest {
            // Held: [oldest, head). After it, or from the start if there is
            // more room there.
            if self.size - self.head >= oldest { (self.head, self.size) } else { (0, oldest) }
        } else {
            // Held: [oldest, size) and [0, head).
            (self.head, oldest)
        }
    }

    /// The plan took [start, end) of what [`Ring::room`] gave; its stretch,
    /// for [`Ring::give`].
    pub(super) fn took(&mut self, start: u32, end: u32) -> (u32, u32) {
        self.head = end;
        if self.ring && end > start {
            self.out.push_back((start, end, false));
            self.used += end - start;
        }
        (start, end)
    }

    /// A plan's results were read: its stretch is free. `none_out`: no plan
    /// is out after it (or none can be, without the relay): the area is
    /// empty again either way.
    pub(super) fn give(&mut self, stretch: (u32, u32), none_out: bool) {
        if none_out {
            self.empty();
            return;
        }
        if !self.ring || stretch.1 <= stretch.0 {
            return;
        }
        if let Some(held) = self.out.iter_mut().find(|h| !h.2 && (h.0, h.1) == stretch) {
            held.2 = true;
            self.used -= stretch.1 - stretch.0;
        }
        // One given back out of turn waits for those before it.
        while self.out.front().is_some_and(|h| h.2) {
            self.out.pop_front();
        }
        if self.out.is_empty() {
            self.head = 0;
        }
    }

    /// Whether the flights in the air should land before the next plan:
    /// half the area taken as a counter, more than three quarters held as a
    /// ring, or the way of taking it is to change.
    pub(super) fn wants_landing(&self, plans_out: u32, want: bool) -> bool {
        if plans_out == 0 {
            return false;
        }
        if want != self.ring {
            return true;
        }
        if self.ring {
            u64::from(self.used) * 4 > u64::from(self.size) * 3
        } else {
            u64::from(self.head) * 2 > u64::from(self.size)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Ring;

    /// Every dword at most one plan out holds.
    fn disjoint(held: &[(u32, u32)]) -> bool {
        held.iter().enumerate().all(|(i, a)| held[i + 1..].iter().all(|b| a.1 <= b.0 || b.1 <= a.0))
    }

    #[test]
    fn as_a_counter_it_is_the_old_taken() {
        let mut r = Ring::new(100);
        assert_eq!(r.room(0, false), (0, 100));
        assert_eq!(r.took(0, 30), (0, 30));
        assert!(!r.wants_landing(1, false));
        assert_eq!(r.room(1, false), (30, 100));
        r.took(30, 60);
        // Over half: the old `taken * 8 > bytes`.
        assert!(r.wants_landing(2, false));
        r.give((0, 30), false);
        // Not empty until none is out.
        assert_eq!(r.room(1, false), (60, 100));
        r.give((30, 60), true);
        assert_eq!(r.room(0, false), (0, 100));
        assert!(!r.wants_landing(0, false));
    }

    #[test]
    fn as_a_ring_stretches_come_back_and_wrap() {
        let mut r = Ring::new(100);
        assert_eq!(r.room(0, true), (0, 100));
        let a = r.took(0, 40);
        assert_eq!(r.room(1, true), (40, 100));
        let b = r.took(40, 70);
        assert!(!r.wants_landing(2, true));
        r.give(a, false);
        // [40, 70) held: 30 after it, 40 before: from the start.
        assert_eq!(r.room(1, true), (0, 40));
        let c = r.took(0, 35);
        assert!(disjoint(&[b, c]));
        // Wrapped: held [40, 70) and [0, 35); room up to the oldest.
        assert_eq!(r.room(2, true), (35, 40));
        r.give(b, false);
        assert_eq!(r.room(1, true), (35, 100));
        r.give(c, true);
        assert_eq!(r.room(0, true), (0, 100));
    }

    #[test]
    fn a_ring_lands_at_three_quarters() {
        let mut r = Ring::new(100);
        r.room(0, true);
        r.took(0, 60);
        assert!(!r.wants_landing(1, true));
        r.room(1, true);
        r.took(60, 80);
        assert!(r.wants_landing(2, true));
    }

    #[test]
    fn given_back_out_of_turn_waits_for_the_older() {
        let mut r = Ring::new(100);
        r.room(0, true);
        let a = r.took(0, 20);
        r.room(1, true);
        let b = r.took(20, 50);
        r.give(b, false);
        // [0, 20) still held: the next goes after the newest.
        assert_eq!(r.room(1, true), (50, 100));
        r.give(a, false);
        assert_eq!(r.room(0, true), (0, 100));
    }

    #[test]
    fn a_flip_waits_for_no_plan_out() {
        let mut r = Ring::new(100);
        r.room(0, false);
        r.took(0, 10);
        // Turned on with a plan out: a landing first, the old way meanwhile.
        assert!(r.wants_landing(1, true));
        assert_eq!(r.room(1, true), (10, 100));
        r.took(10, 20);
        r.give((0, 10), true);
        assert_eq!(r.room(0, true), (0, 100));
        assert!(!r.wants_landing(0, true));
    }

    #[test]
    fn no_two_plans_out_share_a_dword() {
        // Plans of uneven sizes, given back two plans late, not always in
        // turn.
        let mut r = Ring::new(64);
        let mut out: std::collections::VecDeque<(u32, u32)> = Default::default();
        let mut seed = 7u32;
        for _ in 0..10_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let want = (seed >> 16) % 24 + 1;
            if r.wants_landing(out.len() as u32, true) {
                while let Some(s) = out.pop_front() {
                    r.give(s, out.is_empty());
                }
            }
            let (start, limit) = r.room(out.len() as u32, true);
            let end = if limit - start >= want { start + want } else { start };
            out.push_back(r.took(start, end));
            let held: Vec<(u32, u32)> = out.iter().copied().filter(|s| s.1 > s.0).collect();
            assert!(disjoint(&held), "{held:?}");
            assert!(held.iter().all(|s| s.1 <= 64));
            if out.len() > 2 {
                let s = out.remove((seed as usize >> 8) % 2).unwrap();
                r.give(s, out.is_empty());
            }
        }
    }
}
