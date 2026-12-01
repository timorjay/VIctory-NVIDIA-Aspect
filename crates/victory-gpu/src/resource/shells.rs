//! `VICTORY_PLACED_SHELLS=1` (off by default; also by `VICTORY_AB`): the
//! resources of textures the title placed in its own memory
//! ([`super::PLACED_TEXTURES`]) that have had no host copy for
//! `VICTORY_PLACED_SHELLS_S` seconds (120) leave the map, and are freed
//! `VICTORY_PLACED_SHELLS_GRACE_S` seconds (120) later unless something used
//! them meanwhile.
//!
//! The map made a resource for every (address, description) a draw read and
//! kept it for the run; the idle sweeps let go of the host copies, never of
//! the resources. The player's hour of 1 Dec ended with 709,694 title
//! textures without a host copy ("183,826 MB of title memory": the same
//! memory described again and again as the world streams), 11,500 more a
//! minute after the world came up and still climbing. Our own heap grew
//! 1,398 -> 2,540 MB over the same 55 minutes, 1.18 million blocks under
//! 4 KiB of it (+260 MB, about 410 bytes a texture: the resource, its entry
//! in the map and in the table of textures); every sweep over the table of
//! textures walks them all (the idle sweep's look rose from 0.30 to 0.98 ms
//! a look, the memory line's census walks 700,000 each time).
//!
//! A texture is such a shell when it is placed, has no host copy (its lock
//! free and the copy gone), has not been given one for the whole time (its
//! count of copies, [`super::Hosted::copies`], unchanged since this module
//! first found it without one), only the map holds a reference to it, no
//! slot waits for its copy ([`crate::descriptor::waits_for`]), and none of
//! the sweeps' passes is in the middle of it (a copy replaced by one with
//! more levels, made small, woken, taken with its slots).
//!
//! Its going, in two steps, both on this module's thread:
//! - Out of the map and the table of textures, under the map's lock and with
//!   the shell test made again there: from then on a draw that reads such a
//!   view makes a new resource, as the first time, and the threads' caches
//!   of earlier answers are not taken ([`epoch`]).
//! - After the grace, the map's reference is released: the resource goes
//!   with everything noted of it, as when the title releases one of its own
//!   (`Drop for Resource`). If it was used in the grace (a copy made, a
//!   reference taken, a slot waiting), it goes back into the map, or, when
//!   its key has a newer resource now, it stays alive outside the map for
//!   the run, as every placed texture did before (in the table of textures,
//!   so that the sweeps still look after its copy).
//!
//! shortcut: what keeps a raw pointer to a placed resource without a
//! reference and without its host copy is protected by the idle time and
//! the grace alone (minutes): the thread caches (cleared by [`epoch`]),
//! the dead-copies finder's and the memory line's copies of the map (read
//! within a second), nothing else found. Off until a long run with it has
//! shown no device loss, crash or texture that stays missing.

use std::collections::VecDeque;
use std::ops::Bound;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use super::Resource;
use crate::object::This;

/// The map's key: the title address and the description without filler.
type Key = (u64, [u32; 14]);

/// Placed textures looked at in one pass.
const PART: usize = 16_384;
/// Milliseconds between passes.
const EVERY_MS: u64 = 2_000;
/// Most textures taken out of the map, and most freed, in one pass: 384 a
/// second, twice the 190 a second the hour of 1 Dec made. Freeing one asks
/// every table that noted it (`crate::texture::forget` walks the
/// host-written ranges, `crate::descriptor::forget` takes the view table's
/// lock), so a backlog goes over some passes.
const MOST: usize = 768;
/// Frames as well as milliseconds, as the sweeps count idle time.
const FRAMES: u64 = 60;

/// Since the start: textures taken out of the map; freed; back in the map,
/// used in their grace; kept outside it (their key taken meanwhile); passes;
/// their microseconds; the longest pass's.
pub(crate) static SHELLS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Moves on each time textures leave the map: an answer a thread remembers
/// from before that is asked of the map again.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// [`EPOCH`] now.
pub(crate) fn epoch() -> u64 {
    EPOCH.load(Relaxed)
}

/// Whether textures are taken out of the map (the switch).
fn on() -> bool {
    crate::asked!("VICTORY_PLACED_SHELLS")
}

/// The seconds a variable's `text` says (`default` if unset or not a
/// number), held to 10 to 3,600, in milliseconds.
fn seconds_from(text: Option<&str>, default: u64) -> u64 {
    text.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default).clamp(10, 3_600) * 1_000
}

/// How long a texture is without a host copy before it leaves the map.
fn idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| seconds_from(std::env::var("VICTORY_PLACED_SHELLS_S").ok().as_deref(), 120))
}

/// How long it is kept out of the map before it is freed.
fn grace_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| seconds_from(std::env::var("VICTORY_PLACED_SHELLS_GRACE_S").ok().as_deref(), 120))
}

/// A texture out of the map, waiting for its grace.
struct Grave {
    key: Key,
    at: usize,
    /// Its count of host copies when it left.
    copies: u32,
    /// When it left (`crate::host::moment`).
    since: u64,
}

/// Out of the map, oldest first.
static GRAVE: Mutex<VecDeque<Grave>> = Mutex::new(VecDeque::new());

/// Starts the thread once the switch is on (called by the idle sweep).
pub(crate) fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.load(Relaxed) || !on() || STARTED.swap(true, Relaxed) {
        return;
    }
    tracing::info!(
        idle_s = idle_ms() / 1_000,
        grace_s = grace_ms() / 1_000,
        "VICTORY_PLACED_SHELLS: placed textures without a host copy leave the map, and are freed after a grace"
    );
    let run = || {
        let mut cursor = None;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(EVERY_MS));
            // Those out of the map go on to be freed with the switch off.
            let began = std::time::Instant::now();
            bury();
            if on() {
                cursor = pass(cursor);
            }
            let us = began.elapsed().as_micros() as u64;
            SHELLS[4].fetch_add(1, Relaxed);
            SHELLS[5].fetch_add(us, Relaxed);
            SHELLS[6].fetch_max(us, Relaxed);
        }
    };
    if std::thread::Builder::new().name("victory-placed-shells".into()).spawn(run).is_err() {
        STARTED.store(false, Relaxed);
    }
}

/// `r`'s count of host copies if it is a shell now (the module's note);
/// `None` if not, or if its lock is held (a texture in use).
fn shell(r: &Resource) -> Option<u32> {
    let h = &r.host;
    if r.desc.dimension == super::BUFFER
        || !h.placed.load(Relaxed)
        || h.grown.load(Relaxed)
        || h.small.load(Relaxed) != 0
        || h.woken.load(Relaxed)
        || h.slot_evicted.load(Relaxed) != 0
    {
        return None;
    }
    // The map's reference alone: nothing that keeps it alive (an alias's
    // `Held`) has it.
    if crate::object::references(std::ptr::from_ref(r).cast()) != 1 {
        return None;
    }
    // Copies are counted under this lock (`hosted`).
    let made = h.made.try_lock().ok()?;
    if made.is_some() {
        return None;
    }
    let copies = h.copies.load(Relaxed);
    drop(made);
    Some(copies)
}

/// One pass over [`PART`] textures of the map from after `cursor`: marks
/// the shells, takes out of the map those that have been shells for the
/// idle time. Where the next pass begins.
fn pass(cursor: Option<Key>) -> Option<Key> {
    let part: Vec<(Key, usize)> = {
        let map = super::PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
        let from = cursor.map_or(Bound::Unbounded, Bound::Excluded);
        map.range((from, Bound::Unbounded)).take(PART).map(|(k, &r)| (*k, r)).collect()
    };
    let next = if part.len() == PART { part.last().map(|&(k, _)| k) } else { None };
    let idle = idle_ms();
    let mut due = Vec::new();
    for (key, at) in part {
        // SAFETY: a placed texture leaves the map only on this thread and is
        // freed by it only after its grace: alive.
        let r = unsafe { &*(at as *const Resource) };
        let Some(copies) = shell(r) else {
            // (Written only when set: most stay 0.)
            if r.host.shell_since.load(Relaxed) != 0 {
                r.host.shell_since.store(0, Relaxed);
            }
            continue;
        };
        let since = r.host.shell_since.load(Relaxed);
        if since == 0 || r.host.shell_copies.load(Relaxed) != copies {
            // Without a copy from now on, as far as this looks.
            r.host.shell_copies.store(copies, Relaxed);
            r.host.shell_since.store(crate::host::moment().max(1), Relaxed);
        } else if due.len() < MOST && crate::host::long_ago(since, idle, FRAMES) && !crate::descriptor::waits_for(at) {
            due.push((key, at, copies));
        }
    }
    retire(due);
    next
}

/// Takes `due` (key, texture, its count of copies) out of the map and the
/// table of textures, each found a shell again under the map's lock.
fn retire(due: Vec<(Key, usize, u32)>) {
    if due.is_empty() {
        return;
    }
    let since = crate::host::moment();
    let mut gone = Vec::with_capacity(due.len());
    {
        let mut map = super::PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
        for (key, at, copies) in due {
            if map.get(&key) != Some(&at) {
                continue;
            }
            // SAFETY: in the map: alive.
            let r = unsafe { &*(at as *const Resource) };
            if shell(r) != Some(copies) {
                continue;
            }
            map.remove(&key);
            gone.push(Grave { key, at, copies, since });
        }
        if !gone.is_empty() {
            // Under the map's lock: an answer found from now on is the map's.
            EPOCH.fetch_add(1, Relaxed);
        }
    }
    if gone.is_empty() {
        return;
    }
    {
        let mut all = super::textures();
        for g in &gone {
            all.remove(&g.at);
        }
    }
    SHELLS[0].fetch_add(gone.len() as u64, Relaxed);
    GRAVE.lock().unwrap_or_else(|e| e.into_inner()).extend(gone);
}

/// Frees up to [`MOST`] textures whose grace is over and that are shells
/// still; the others go back ([`back`]).
fn bury() {
    let grace = grace_ms();
    let due: Vec<Grave> = {
        let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
        let n = grave.iter().take(MOST).take_while(|g| crate::host::long_ago(g.since, grace, FRAMES)).count();
        grave.drain(..n).collect()
    };
    for g in due {
        // SAFETY: out of the map since `g.since`; freed only here.
        let r = unsafe { &*(g.at as *const Resource) };
        if shell(r) == Some(g.copies) && !crate::descriptor::waits_for(g.at) {
            // The map's reference, the last one: the resource goes with
            // everything noted of it (`Drop for Resource`).
            super::resource_release(g.at as This);
            SHELLS[1].fetch_add(1, Relaxed);
        } else {
            back(g);
        }
    }
}

/// A texture used in its grace: back into the map under its key if that
/// is free, and into the table of textures either way.
fn back(g: Grave) {
    // SAFETY: as in `bury`.
    let r = unsafe { &*(g.at as *const Resource) };
    r.host.shell_since.store(0, Relaxed);
    let home = {
        let mut map = super::PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
        match map.entry(g.key) {
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(g.at);
                true
            }
            std::collections::btree_map::Entry::Occupied(_) => false,
        }
    };
    super::textures().insert(g.at);
    SHELLS[if home { 2 } else { 3 }].fetch_add(1, Relaxed);
}

/// For the memory line: what this module has done, if it was ever on.
#[cfg(feature = "diagnostics")]
pub(crate) fn line() -> Option<String> {
    let [out, freed, home, kept, passes, us, longest] = SHELLS.each_ref().map(|s| s.load(Relaxed));
    if passes == 0 {
        return None;
    }
    let waiting = GRAVE.lock().unwrap_or_else(|e| e.into_inner()).len();
    // The resource, its map entry (key, value, the tree's share) and its
    // place in the table of textures.
    let each = size_of::<Resource>() + 2 * size_of::<(Key, usize)>() + 16;
    Some(format!(
        "placed textures without a host copy (VICTORY_PLACED_SHELLS): since the start {out} out of the map, {freed} \
         freed (about {:.0} MB of resources and their entries, {each} bytes each), {home} back in the map and {kept} \
         kept outside it as used in their grace; {waiting} waiting for their grace now; {passes} passes, {:.2} ms each, \
         the longest {:.1} ms",
        (freed as usize * each) as f64 / (1 << 20) as f64,
        us as f64 / passes as f64 / 1e3,
        longest as f64 / 1e3,
    ))
}

#[cfg(test)]
mod tests {
    use super::seconds_from;

    #[test]
    fn times_are_read_and_held() {
        assert_eq!(seconds_from(None, 120), 120_000);
        assert_eq!(seconds_from(Some(" 300 "), 120), 300_000);
        assert_eq!(seconds_from(Some("1"), 120), 10_000);
        assert_eq!(seconds_from(Some("99999"), 120), 3_600_000);
        assert_eq!(seconds_from(Some("soon"), 120), 120_000);
    }
}
