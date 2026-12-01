//! Exchanges between the two host waves of 32 that run one console wave of 64 lanes (NVIDIA,
//! `exchange` in `lower.rs`) with one meeting of the group where they took two
//! (`VICTORY_LEAN_EXCHANGES`, [`super::super::lean_exchanges`]; off by default).
//!
//! An exchange is: each half stores its dword in its console wave's pair of LDS dwords, the
//! group meets (a group barrier with a shared-memory fence), both halves load both dwords, and
//! the group meets again so that the next exchange's store cannot overwrite a dword the other
//! half has still to load. A first-lane read, a lane mask read as a number, a branch the wave
//! takes together, a wave reduction: each is one or two exchanges, and every meeting stops
//! both host waves until the slower one arrives. (Meetings are what cost: trustno1-coder/
//! VIctory-NVIDIA 89cfae29 measured the decal heap's relocation pass at 11.9 ms of the card a
//! frame with its meetings before LDS accesses, `VICTORY_WAVE_MEETINGS_LEAN` here. It also
//! names a one-meeting exchange, for its own console waves' meetings; this one is written for
//! this tree's exchanges, from the reasoning below, not from that code.)
//!
//! In a sample of 500 of this title's compute programs (the shader cache of 1 Dec), 20 exchange;
//! they hold about 300 exchanges and 1,000 group barriers, about 600 of them the exchanges'.
//! Both bits together leave out about 185 of those (about 18 % of those programs' barriers).
//!
//! Bit [`ONE_MEETING`](super::super::lean::ONE_MEETING): each console wave gets a second
//! pair, and exchanges in a row use the two in turn. The second meeting is left out: a half
//! that stores for an exchange has passed the meeting of the exchange before it, which the
//! other half reached only after loading what the exchange before that left in the same pair.
//! "In a row" is known only inside one host block (its instructions run in the order they
//! were added; a guarded store's region counts as its block's, as it holds no meeting): the
//! first exchange of a block meets the group before its store instead, as the second meeting
//! of whatever exchange ran last did. So no exchange costs more than two meetings, and the
//! second and later of a block one each. Where the second pair does not fit in the 32 KiB a
//! group may share on the host, the program keeps the old exchanges.
//!
//! Bit [`ANSWERS`](super::super::lean::ANSWERS): the halves' answers to "has some lane here
//! this bit" (a first-lane read under a guard asks whether either half has a lane in EXEC; a
//! branch the wave takes together, SCC of a mask operation) are exchanged once per host block
//! and boolean: a second question about the same boolean in the same block (or past a
//! guarded region after it) takes the first one's answers. The lanes that run a block do not
//! change inside it, so the answers are the same.
//!
//! Both are exact: every lane reads the values it read before.

use super::{Lower, V};

impl<'a> Lower<'a> {
    /// For an exchange in host block `at` whose console wave's first dword is `pair`: the first
    /// dword of the pair it uses, and whether that is the second pair. Without
    /// `VICTORY_LEAN_EXCHANGES` the first, as before. With it, the other pair than the exchange
    /// before it in `at`; the first if there is none, after a meeting of the group (in `at`, where
    /// the exchange meets the group anyway).
    pub(super) fn exchange_slots(&mut self, at: usize, pair: V) -> (V, bool) {
        let Some(apart) = self.lean_pairs else {
            return (pair, false);
        };
        let second = match self.lean_last {
            Some((b, last)) if b == at => {
                super::super::switch_counted(super::super::LEAN);
                !last
            }
            _ => {
                self.group_sync(at);
                false
            }
        };
        if !second {
            return (pair, false);
        }
        let k = self.s.m.i32(apart);
        (self.s.m.bin(at, super::Bin::Add, pair, k), true)
    }

    /// The end of an exchange in host block `at` that used the second pair if `second`
    /// ([`Self::exchange_slots`]): its second meeting, unless `VICTORY_LEAN_EXCHANGES` leaves it
    /// out.
    pub(super) fn exchange_done(&mut self, at: usize, second: bool) {
        if self.lean_pairs.is_some() {
            self.lean_last = Some((at, second));
        } else {
            self.group_sync(at);
        }
    }

    /// A guarded region began in host block `head` and joined in `join` (`end_guarded`): what
    /// the exchanges knew of `head` holds at the start of `join`, which only `head` and the
    /// region lead to. The region holds no meeting (not every lane runs it), and no exchange
    /// of its own but a guarded store that one of `head` made ([`Self::exchange_slots`] ran
    /// in `head` for it).
    pub(super) fn exchanges_joined(&mut self, head: usize, join: usize) {
        if let Some((b, second)) = self.lean_last
            && b == head
        {
            self.lean_last = Some((join, second));
        }
        for answer in self.answers.values_mut() {
            if answer.0 == head {
                answer.0 = join;
            }
        }
    }

    /// The halves' answers (lower's, upper's: 1 or 0) to whether some lane of theirs that runs
    /// host block `at` holds `bit`, when they were exchanged there before
    /// (`VICTORY_LEAN_EXCHANGES` bit [`ANSWERS`](super::super::lean::ANSWERS)).
    pub(super) fn known_answers(&self, at: usize, bit: V) -> Option<(V, V)> {
        if !self.keeps_answers() {
            return None;
        }
        let &(b, lo, hi) = self.answers.get(&bit)?;
        if b != at {
            return None;
        }
        super::super::switch_counted(super::super::ANSWERED);
        Some((lo, hi))
    }

    /// `some` (1 if some lane of this half that runs `at` holds `bit`, else 0) exchanged in
    /// host block `at`: the halves' answers, kept for [`Self::known_answers`].
    pub(super) fn exchange_answers(&mut self, at: usize, bit: V, some: V) -> (V, V) {
        let (lo, hi) = self.exchange_halves(at, some);
        if self.keeps_answers() {
            self.answers.insert(bit, (at, lo, hi));
        }
        (lo, hi)
    }

    /// Whether answers are kept: the switch's bit, in a compute program whose halves exchange
    /// (a pixel program's first-lane read counts helper lanes its own way).
    fn keeps_answers(&self) -> bool {
        super::super::lean_exchanges() & super::super::lean::ANSWERS != 0
            && !self.s.pixel
            && self.exchange.as_ref().is_some_and(|e| !e.1)
            && !self.local
    }
}
