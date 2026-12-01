//! `VICTORY_DEAD_COPIES=1` (off by default; also by `VICTORY_AB`): host
//! copies that are dead weight let go after `VICTORY_DEAD_COPIES_MS` idle
//! (30,000 by default) whatever the card's fill.
//!
//! The idle sweep ([`super::let_go_idle`]) keeps the host copies of textures
//! the title fills for ten minutes while the card is under 88 % of its
//! budget (`crate::host::vram_keep`), and lets go of dead render-target
//! copies only once it is over that line ([`super::dead_targets`]). The
//! title places 1,000 to 2,900 textures at new addresses and descriptions
//! every 20 s or so, and about half of what was kept was dead: at minute 8
//! of a 15-minute run, 41,956 copies (1,644 MB) shared their title memory's
//! start with a texture of another description, 1,211 MB were copies whose
//! title memory was not mapped any more (the memory line's estimate), and
//! dead render-target copies (789, 1,737 MB) and depth twins (24 to 88 MB)
//! grew too. Private memory rose about 3 GB in the first ten minutes.
//!
//! A host copy is dead here when it is placed ([`super::PLACED_TEXTURES`]),
//! nothing has used it for that time, no list not yet reset and no slot
//! holds it (the tests of [`super::let_go_idle`] and [`super::dead_targets`],
//! under its lock), and either
//! - another description at its title address was used after it (it was
//!   re-described: the title placed another texture in its memory). For a
//!   copy the host renders to or wrote, the later one must be such a
//!   texture too: a texture the title fills at a target's memory can be a
//!   view that reads the target ([`super::alias_of`]: light packed into
//!   R32_UINT by compute shaders and sampled as R9G9B9E5), and the target's
//!   contents exist on the host alone; or
//! - its title memory is not mapped now (its first page, as the memory
//!   line and [`super::dead_targets`] ask).
//!
//! A copy of a texture the title fills goes as the idle sweep lets one go
//! (made again from title memory at its next use); one the host renders to
//! or wrote, with its twin, as [`super::dead_targets`] lets one go (made
//! anew, as the first time, if the title draws with it again).
//!
//! The pass runs at most once a second and looks at [`PART`] textures from
//! where the last one stopped. Which descriptions were used last at each
//! address is found on a thread of its own each time the pass begins
//! again from the first texture: the map of placed textures holds a
//! hundred thousand of them after some minutes, and reading when each was
//! used is a cache miss each.

/// For each placed texture with a later use of another description at its
/// address: the last use there of any description, and of one the host
/// renders to or writes ([`newer_uses`]).
pub(crate) type Later = std::collections::HashMap<usize, [u64; 2]>;

/// Why a host copy is dead weight.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dead {
    /// Its title memory is not mapped now.
    Unmapped,
    /// Another description at its title address was used after it.
    Redescribed,
}

/// What [`dead_why`] weighs of a host copy.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    /// A texture of the placed map.
    pub(crate) placed: bool,
    /// When it was last used (`crate::host::moment`; 0: not since it was
    /// let go, or never).
    pub(crate) used: u64,
    /// The last use of another description at its address that counts for
    /// it (0: none known).
    pub(crate) newer: u64,
    /// Not used for the idle time.
    pub(crate) idle: bool,
    /// Held by something besides its title texture: a list not yet reset
    /// or a descriptor slot.
    pub(crate) held: bool,
}

/// Whether a host copy is dead weight, and why. `unmapped` asks Windows
/// whether its title memory is mapped (`true`: not): asked last, and only
/// when nothing else has decided already.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn dead_why(look: Look, unmapped: impl FnOnce() -> bool) -> Option<Dead> {
    if !look.placed || look.used == 0 || !look.idle || look.held {
        return None;
    }
    // Moments grow with frames (high half) and time (low half): a later
    // use is a larger number.
    if look.newer > look.used {
        return Some(Dead::Redescribed);
    }
    unmapped().then_some(Dead::Unmapped)
}

/// From the placed textures as (address, resource, last use, whether the
/// host renders to or writes it), in address order: for each texture at an
/// address that has another used after it, the last use there of any
/// description and the last use of one the host renders to or writes (0:
/// none). A texture used last at its address, or alone there, is not in
/// the map.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn newer_uses(placed: &[(u64, usize, u64, bool)]) -> Later {
    let mut newer = std::collections::HashMap::new();
    let mut i = 0;
    while i < placed.len() {
        let at = placed[i].0;
        let j = i + placed[i..].iter().take_while(|e| e.0 == at).count();
        let group = &placed[i..j];
        if group.len() > 1 {
            let any = group.iter().map(|e| e.2).max().unwrap_or(0);
            let target = group.iter().filter(|e| e.3).map(|e| e.2).max().unwrap_or(0);
            for &(_, r, used, _) in group {
                if used != 0 && used < any {
                    newer.insert(r, [any, target]);
                }
            }
        }
        i = j;
    }
    newer
}

/// `VICTORY_DEAD_COPIES_MS` as written: the idle time in milliseconds,
/// 30,000 when unset or not a number, held to 1,500 (the idle sweep's
/// shortest, under pressure) to 600,000 (its longest).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn idle_ms_from(text: Option<&str>) -> u64 {
    text.and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(30_000).clamp(1_500, 600_000)
}

/// Host copies let go by the pass since the start, a count and the bytes
/// (twins included) each: of textures the title fills whose memory is not
/// mapped, of those re-described; of textures the host renders to or
/// wrote whose memory is not mapped, of those re-described.
#[cfg(windows)]
pub(crate) static DEAD_COPIES: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// Textures looked at by one pass.
#[cfg(windows)]
const PART: usize = 8192;

/// Times Windows is asked about title memory in one pass, at most.
#[cfg(windows)]
const QUERIES: usize = 2048;

/// Milliseconds between passes, at least.
#[cfg(windows)]
const EVERY_MS: u64 = 1_000;

/// The idle time ([`idle_ms_from`]), read once.
#[cfg(windows)]
fn idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| idle_ms_from(std::env::var("VICTORY_DEAD_COPIES_MS").ok().as_deref()))
}

/// Where the next pass begins in the table of textures (0: at the first,
/// and the map of later uses is found again).
#[cfg(windows)]
pub(crate) struct Pass {
    from: usize,
}

#[cfg(windows)]
static PASS: std::sync::Mutex<Pass> = std::sync::Mutex::new(Pass { from: 0 });

/// The last map of later uses ([`newer_uses`]), and whether a thread is
/// finding the next.
#[cfg(windows)]
static NEWER: std::sync::Mutex<Option<std::sync::Arc<Later>>> =
    std::sync::Mutex::new(None);
#[cfg(windows)]
static FINDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Finds the map of later uses on a thread of its own, unless one is at it.
/// The placed map's lock is held only while its entries are copied out;
/// its resources are kept for the run, so reading them needs no lock.
#[cfg(windows)]
fn find_newer() {
    use std::sync::atomic::Ordering::Relaxed;
    if FINDING.swap(true, Relaxed) {
        return;
    }
    let find = || {
        let entries: Vec<(u64, usize)> = super::PLACED_TEXTURES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&(at, _), &r)| (at, r))
            .collect();
        let placed: Vec<(u64, usize, u64, bool)> = entries
            .into_iter()
            .map(|(at, r)| {
                // SAFETY: placed resources are kept for the run, or
                // (`super::shells`) freed minutes after they left the map
                // these were copied from.
                let res = unsafe { &*(r as *const super::Resource) };
                (at, r, res.host.used.load(Relaxed), !super::fills(&res.desc))
            })
            .collect();
        let newer = newer_uses(&placed);
        *NEWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::sync::Arc::new(newer));
        FINDING.store(false, Relaxed);
    };
    if std::thread::Builder::new().name("dead copies".into()).spawn(find).is_err() {
        FINDING.store(false, Relaxed);
    }
}

/// The pass, if the switch is on and one is due: taken before the table of
/// textures is locked ([`super::let_go_idle`]).
#[cfg(windows)]
pub(crate) fn due() -> Option<std::sync::MutexGuard<'static, Pass>> {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::asked!("VICTORY_DEAD_COPIES") {
        return None;
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    if now < NEXT.load(Relaxed) {
        return None;
    }
    let pass = PASS.try_lock().ok()?;
    NEXT.store(now + EVERY_MS, Relaxed);
    if pass.from == 0 {
        find_newer();
    }
    Some(pass)
}

/// One pass over [`PART`] textures of `all` (the table of textures, locked
/// by the caller): lets go of the dead host copies among them. The bytes
/// let go.
#[cfg(windows)]
pub(crate) fn sweep(all: &std::collections::BTreeSet<usize>, mut pass: std::sync::MutexGuard<'static, Pass>) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    // The idle sweep's frames for copies it lets go, `dead_targets`' for
    // the others.
    const IDLE_FRAMES: u64 = 4;
    const TARGET_FRAMES: u64 = 60;
    let ms = idle_ms();
    let newer = NEWER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (mut queries, mut next) = (0usize, 0usize);
    let (mut went, mut bytes) = (0u64, 0u64);
    for (looked, &at) in all.range(pass.from..).enumerate() {
        if looked == PART {
            next = at;
            break;
        }
        // SAFETY: as in `let_go_idle`, under the same lock.
        let r = unsafe { &*(at as *const super::Resource) };
        // (Cheap tests first, without the texture's lock.)
        let used = r.host.used.load(Relaxed);
        if used == 0 || !r.host.placed.load(Relaxed) || !crate::host::long_ago(used, ms, IDLE_FRAMES) {
            continue;
        }
        // As the idle sweep tells its copies from the others.
        let filled = super::fills(&r.desc) && !crate::texture::host_wrote(at);
        if !filled && !crate::host::long_ago(used, ms, TARGET_FRAMES) {
            continue;
        }
        let later = newer.as_ref().and_then(|n| n.get(&at)).map_or(0, |n| if filled { n[0] } else { n[1] });
        let frames = if filled { IDLE_FRAMES } else { TARGET_FRAMES };
        // Its first page, as the memory line asks; within the pass's
        // budget of questions (the rest wait for the next round).
        let unmapped = || {
            if queries >= QUERIES {
                return false;
            }
            queries += 1;
            !crate::texture::committed(r.data().cast_const(), 1)
        };
        let gone = {
            let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
            let why = made.as_ref().and_then(|(host, _)| {
                let used = r.host.used.load(Relaxed);
                let look = Look {
                    placed: true,
                    used,
                    newer: later,
                    idle: crate::host::long_ago(used, ms, frames),
                    held: !(std::sync::Arc::strong_count(host) == 1 && crate::host::references(&host.texture) == 1),
                };
                dead_why(look, unmapped)
            });
            match why {
                Some(why) => {
                    if filled {
                        // As the idle sweep: under the lock, the next use
                        // must not find the staging state of the texture
                        // let go, and the looks pass it by until a use
                        // makes its copy again.
                        crate::texture::unstage(at as crate::object::This);
                        r.host.wanted.store(u32::MAX, Relaxed);
                        r.host.used.store(0, Relaxed);
                    }
                    made.take().map(|m| (m, why))
                }
                None => None,
            }
        };
        let Some(((host, twin), why)) = gone else { continue };
        r.host.gone.store(true, Relaxed);
        let size = if filled {
            super::KINDS[2].fetch_add(1, Relaxed);
            super::KINDS[3].fetch_add(host.bytes, Relaxed);
            host.bytes
        } else {
            crate::texture::forget(at);
            host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes)
        };
        let i = usize::from(!filled) * 4 + usize::from(why == Dead::Redescribed) * 2;
        DEAD_COPIES[i].fetch_add(1, Relaxed);
        DEAD_COPIES[i + 1].fetch_add(size, Relaxed);
        went += 1;
        bytes += size;
        crate::host::retire(host);
        if !filled && let Some(twin) = twin {
            crate::host::retire(twin);
        }
    }
    pass.from = next;
    if went > 0 {
        crate::host::trail(|| {
            format!(
                "sweep: {went} dead host copies let go (VICTORY_DEAD_COPIES: re-described or title memory not mapped, idle {ms} ms, held by no list and no slot; {} KiB)",
                bytes >> 10
            )
        });
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(used: u64, newer: u64) -> Look {
        Look { placed: true, used, newer, idle: true, held: false }
    }

    /// A copy used after it at its address goes as re-described without
    /// asking Windows; otherwise only one whose memory is not mapped goes.
    #[test]
    fn dead_copies_are_told_apart() {
        let never = || -> bool { panic!("asked about the memory") };
        assert_eq!(dead_why(look(10, 11), never), Some(Dead::Redescribed));
        assert_eq!(dead_why(look(10, 0), || true), Some(Dead::Unmapped));
        assert_eq!(dead_why(look(10, 10), || true), Some(Dead::Unmapped));
        assert_eq!(dead_why(look(10, 9), || false), None);
        assert_eq!(dead_why(look(10, 0), || false), None);
    }

    /// What holds a copy, or its being used lately, keeps it whatever else
    /// says it is dead.
    #[test]
    fn held_used_or_unplaced_copies_stay() {
        let never = || -> bool { panic!("asked about the memory") };
        assert_eq!(dead_why(Look { held: true, ..look(10, 11) }, never), None);
        assert_eq!(dead_why(Look { idle: false, ..look(10, 11) }, never), None);
        assert_eq!(dead_why(Look { placed: false, ..look(10, 11) }, never), None);
        assert_eq!(dead_why(look(0, 11), never), None);
    }

    /// Each texture used before another at its address learns the last use
    /// there, of any and of a target; the last used and those alone are
    /// left out.
    #[test]
    fn later_uses_are_found_by_address() {
        let placed = [
            (0x1000, 1, 5, false),
            (0x1000, 2, 9, false),
            (0x1000, 3, 7, true),
            (0x2000, 4, 3, true),
            (0x3000, 5, 0, false),
            (0x3000, 6, 4, false),
        ];
        let newer = newer_uses(&placed);
        assert_eq!(newer.get(&1), Some(&[9, 7]));
        assert_eq!(newer.get(&3), Some(&[9, 7]));
        assert_eq!(newer.get(&2), None, "the last used there");
        assert_eq!(newer.get(&4), None, "alone at its address");
        assert_eq!(newer.get(&5), None, "never used (or let go)");
        assert_eq!(newer.get(&6), None);
        assert_eq!(newer.len(), 2);
    }

    /// A target re-described only by textures the title fills is not dead
    /// by that: the later use that counts for it is a target's.
    #[test]
    fn a_target_needs_a_later_target() {
        let placed = [(0x1000, 1, 5, true), (0x1000, 2, 9, false)];
        let newer = newer_uses(&placed);
        let [any, target] = newer[&1];
        assert_eq!(dead_why(look(5, target), || false), None);
        assert_eq!(dead_why(look(5, any), || false), Some(Dead::Redescribed));
    }

    #[test]
    fn idle_time_is_read_and_held() {
        assert_eq!(idle_ms_from(None), 30_000);
        assert_eq!(idle_ms_from(Some(" 45000 ")), 45_000);
        assert_eq!(idle_ms_from(Some("x")), 30_000);
        assert_eq!(idle_ms_from(Some("10")), 1_500);
        assert_eq!(idle_ms_from(Some("99999999")), 600_000);
    }
}
