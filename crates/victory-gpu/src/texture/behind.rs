//! The turn hashes of guarded textures taken behind the submitting thread
//! (`VICTORY_TEXTURE_HASH_BEHIND=1`, off by default; also by `VICTORY_AB`).
//! Ported from El1xr (kylepelham/El1xr) `texture/hash_behind.rs`, commit
//! 30ae82173b99 "VICTORY_TEXTURE_HASH_BEHIND takes the looks for unseen
//! texture writes off the texture checks the submitting thread waits for",
//! GPL-3.0, with our digest in place of blake3.
//!
//! Every eighth frame (`VICTORY_TEXTURE_HASH_EVERY`), a guarded texture no
//! write was seen to is hashed whole all the same, in case a write went past
//! the guards (another view of its pages). That hash runs inside the
//! submission's texture checks, which the submitting thread joins. El1xr
//! measured (b5 part I, settled): "33 joins a frame, 204 textures, 4.4 ms of
//! check time on the threads and 3.2 ms of the submitting thread at the
//! joins, of which the looks were 48 textures, 16.8 MB and 3.2 ms; they found
//! no change"; with the switch "run_other 7.83 -> 6.30, prep -1.78" (b5K).
//! Here the turn hashes are fewer (`VICTORY_TURN_ONCE`, about 7.5 MB a frame)
//! and the digest is faster than blake3, so expect less.
//!
//! With the switch such a turn hash (only that: a seen write, a hot texture,
//! a partly mapped one are hashed at the check as before) is handed to two
//! threads of its own, and the check goes on as if the texture were
//! unchanged, which it nearly always is. The thread hashes the memory in
//! place, under the remap lock as the check would, and compares with the
//! hash the staging buffer was detiled from. If they differ, the texture's
//! next check hashes it whole at once and counts the unseen write (it turns
//! hot then). So a write the guards missed shows at most one check later.
//!
//! A texture has at most one look under way ([`Behind::Pending`]); a result
//! for a staging buffer hashed again since the look began is dropped.
//! Our remap lock is one for all title memory, not El1xr's by range: a look
//! holds it as long as the check's own hash would, beside the checks.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};

use super::Digest;

/// Whether turn hashes are taken behind (`VICTORY_TEXTURE_HASH_BEHIND`).
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_TEXTURE_HASH_BEHIND")
}

/// A texture's look behind, kept in its staging buffer's `Last`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Behind {
    #[default]
    Idle,
    /// A look under way, against the hash the buffer was detiled from.
    Pending(Digest),
    /// A look found the memory changed, or could not read it in place: the
    /// next check hashes the texture whole.
    Found,
}

/// What a guarded texture's check does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Look {
    /// Nothing changed: the check is done.
    Skip,
    /// Hash the texture now, as without the switch.
    Read,
    /// Hand the hash to the threads ([`queue`]) and take the texture as
    /// unchanged; the result comes back through [`landed`].
    Behind(Digest),
}

/// The check of a guarded texture: `unwritten`, no write was seen since its
/// last check; `turn`, its turn hash is due; `exempt`, it is hashed at every
/// check (hot); `can`, a look may run behind; `hash`, what the buffer was
/// detiled from. With the switch off and no look under way this is the
/// check as it was: skip only when unwritten, not hot and not its turn.
pub(super) fn look(behind: &mut Behind, on: bool, unwritten: bool, turn: bool, exempt: bool, can: bool, hash: Option<Digest>) -> Look {
    if *behind == Behind::Found {
        *behind = Behind::Idle;
        return Look::Read;
    }
    if !unwritten || exempt {
        return Look::Read;
    }
    if !turn {
        return Look::Skip;
    }
    match hash {
        Some(_) if matches!(behind, Behind::Pending(_)) && on && can => Look::Skip,
        Some(hash) if on && can => {
            *behind = Behind::Pending(hash);
            STATS[QUEUED].fetch_add(1, Relaxed);
            Look::Behind(hash)
        }
        _ => Look::Read,
    }
}

/// What a look found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Same,
    Changed,
    /// Not readable in place now (partly mapped, or being remapped).
    Unread,
}

/// A look against `expect` came back with `seen`; `hash` is what the buffer
/// was detiled from now (`None`: not known). Returns whether the result
/// stands (the buffer was not hashed again since the look began).
pub(super) fn landed(behind: &mut Behind, hash: Option<Digest>, expect: Digest, seen: Seen) -> bool {
    if *behind != Behind::Pending(expect) {
        STATS[DROPPED].fetch_add(1, Relaxed);
        return false;
    }
    if hash != Some(expect) {
        *behind = Behind::Idle;
        STATS[DROPPED].fetch_add(1, Relaxed);
        return false;
    }
    *behind = match seen {
        Seen::Same => Behind::Idle,
        Seen::Changed => {
            STATS[FOUND].fetch_add(1, Relaxed);
            Behind::Found
        }
        Seen::Unread => {
            STATS[UNREAD].fetch_add(1, Relaxed);
            Behind::Found
        }
    };
    true
}

/// `tiled`, the texture's memory read in place, against `expect`; timed.
pub(super) fn hash_against(tiled: &[u8], expect: Digest) -> Seen {
    let at = std::time::Instant::now();
    let seen = if super::digest(tiled) == expect { Seen::Same } else { Seen::Changed };
    STATS[DONE].fetch_add(1, Relaxed);
    STATS[BYTES].fetch_add(tiled.len() as u64, Relaxed);
    STATS[NS].fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
    seen
}

const QUEUED: usize = 0;
const DONE: usize = 1;
const BYTES: usize = 2;
const NS: usize = 3;
const FOUND: usize = 4;
const UNREAD: usize = 5;
const DROPPED: usize = 6;
const SLOTS: usize = 7;

static STATS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

/// The threads the looks run on: few, the looks are a few megabytes a frame
/// and nothing waits for them.
const THREADS: usize = 2;

type Job = Box<dyn FnOnce() + Send>;

struct Pool {
    state: Mutex<(VecDeque<Job>, usize)>,
    ready: Condvar,
    #[cfg(test)]
    idle: Condvar,
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            state: Mutex::new((VecDeque::new(), 0)),
            ready: Condvar::new(),
            #[cfg(test)]
            idle: Condvar::new(),
        }));
        for i in 0..THREADS {
            let spawned = std::thread::Builder::new().name(format!("victory-hash-behind-{i}")).spawn(move || work(pool));
            if let Err(e) = spawned {
                tracing::warn!("a texture look thread did not start ({e})");
            }
        }
        pool
    })
}

fn work(pool: &'static Pool) {
    loop {
        let job = {
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = state.0.pop_front() {
                    state.1 += 1;
                    break job;
                }
                state = pool.ready.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        job();
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        state.1 -= 1;
        #[cfg(test)]
        if state.0.is_empty() && state.1 == 0 {
            pool.idle.notify_all();
        }
    }
}

/// Runs `job` on a look thread.
pub(super) fn queue(job: impl FnOnce() + Send + 'static) {
    let pool = pool();
    pool.state.lock().unwrap_or_else(|e| e.into_inner()).0.push_back(Box::new(job));
    pool.ready.notify_one();
}

/// Tests: returns once every queued look has run.
#[cfg(test)]
pub(super) fn wait_idle() {
    let pool = pool();
    let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
    while !(state.0.is_empty() && state.1 == 0) {
        state = pool.idle.wait(state).unwrap_or_else(|e| e.into_inner());
    }
}

/// For the frame line: the looks since the last one, per frame.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) -> Option<String> {
    let [queued, done, bytes, ns, found, unread, dropped] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    if queued + done + dropped == 0 || frames <= 0.0 {
        return None;
    }
    Some(format!(
        "turn hashes behind the submitting thread per frame (VICTORY_TEXTURE_HASH_BEHIND is {}): {:.1} queued, {:.1} hashed, \
         {:.1} MB, {:.2} ms on their threads; since the last line {found} found changed and {unread} not readable in place (both \
         hashed at the texture's next check), {dropped} dropped (the texture was hashed since)",
        if on() { "on" } else { "off" },
        queued as f64 / frames,
        done as f64 / frames,
        bytes as f64 / 1e6 / frames,
        ns as f64 / 1e6 / frames,
    ))
}

#[cfg(test)]
mod tests {
    use super::{Behind, Look, Seen, landed, look};
    use crate::texture::Digest;

    /// With the switch off and nothing under way, the check is as it was;
    /// on, a turn goes behind once, a second turn while it runs is skipped,
    /// a hot or written texture is read at the check.
    #[test]
    fn looks_go_behind_only_on_a_turn() {
        let h = Digest(7);
        let mut b = Behind::Idle;
        assert_eq!(look(&mut b, false, true, true, false, true, Some(h)), Look::Read);
        assert_eq!(look(&mut b, false, true, false, false, true, Some(h)), Look::Skip);
        assert_eq!(look(&mut b, false, true, false, true, true, Some(h)), Look::Read);
        assert_eq!(look(&mut b, false, false, false, false, true, Some(h)), Look::Read);
        assert_eq!(b, Behind::Idle);
        assert_eq!(look(&mut b, true, true, true, true, true, Some(h)), Look::Read, "hot: at the check");
        assert_eq!(look(&mut b, true, true, true, false, false, Some(h)), Look::Read, "cannot");
        assert_eq!(look(&mut b, true, true, true, false, true, None), Look::Read, "no hash yet");
        assert_eq!(look(&mut b, true, true, true, false, true, Some(h)), Look::Behind(h));
        assert_eq!(look(&mut b, true, true, true, false, true, Some(h)), Look::Skip, "one at a time");
        assert_eq!(look(&mut b, true, false, false, false, true, Some(h)), Look::Read, "a seen write");
    }

    /// A found change makes the next check read; a result for a buffer
    /// hashed since is dropped.
    #[test]
    fn a_found_change_reads_at_the_next_check() {
        let (h, g) = (Digest(7), Digest(8));
        let mut b = Behind::Pending(h);
        assert!(landed(&mut b, Some(h), h, Seen::Changed));
        assert_eq!(b, Behind::Found);
        assert_eq!(look(&mut b, true, true, false, false, true, Some(h)), Look::Read);
        assert_eq!(b, Behind::Idle);
        let mut b = Behind::Pending(h);
        assert!(!landed(&mut b, Some(g), h, Seen::Changed));
        assert_eq!(b, Behind::Idle);
        let mut b = Behind::Pending(h);
        assert!(landed(&mut b, Some(h), h, Seen::Same));
        assert_eq!(b, Behind::Idle);
        let mut b = Behind::Pending(h);
        assert!(landed(&mut b, Some(h), h, Seen::Unread));
        assert_eq!(b, Behind::Found);
        let mut b = Behind::Idle;
        assert!(!landed(&mut b, Some(h), h, Seen::Same));
    }

    /// Queued looks run on the look threads.
    #[test]
    fn queued_looks_run() {
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        for _ in 0..10 {
            let ran = ran.clone();
            super::queue(move || {
                ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            });
        }
        super::wait_idle();
        assert_eq!(ran.load(std::sync::atomic::Ordering::Relaxed), 10);
    }
}
