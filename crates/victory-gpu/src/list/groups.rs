//! The title's enhanced barriers (`barrier_groups`), read: what the one wait
//! recorded in their place has to order.
//!
//! Every call of the title's barrier groups was one UAV barrier on no
//! resource: earlier shader writes before everything later, on every
//! resource. The runs of 1 Dec (`gpucheck-*`, 1080p/720p/540p) counted 876
//! to 882 such waits a frame (with the pipeline syncs), and about 200 more of
//! ours around the indirect clamps: some 1,300 points a frame where the card
//! runs dry before going on, at ~50 ms a frame and 11,000 draws. The card was
//! 100 % busy at 73-111 W of 250 and its frame time did not follow the pixel
//! count: the shape of work drained often, not of work that is too much.
//!
//! Each barrier of a group has the same four first words, whatever its kind
//! (global 16 bytes, texture 64, buffer 40; groups of 16 bytes: kind, count,
//! barriers), as on PC: the stages that must be done before it (sync before),
//! the stages after it that wait (sync after), and the accesses made visible
//! (access before, access after). Texture layouts are not needed here: every
//! host use of a title texture moves its host copy to the state it needs with
//! a transition of its own (`crate::list::ensure_state_as`), which orders that
//! texture by itself. So only the waits matter, and [`fold`] folds a call's
//! barriers into one scope ([`Order`]):
//!
//! - every barrier's sync before is none: nothing earlier is waited for, so
//!   no wait at all is needed (`VICTORY_GROUPS_NOTHING_BEFORE`, exact);
//! - otherwise the union of the stages and accesses, as one global barrier
//!   of the enhanced kind instead of the UAV barrier
//!   (`VICTORY_GROUPS_SCOPED`): a draw after a compute pass no longer waits for
//!   earlier draws to finish when the title said it waits for compute only,
//!   and caches are flushed only for the accesses named. Widened so that our
//!   stand-ins are covered: any shader stage stands for all of them (ours
//!   may run a title stage as another: indirect clamps and launches read
//!   arguments in shaders, ray tracing stand-ins run as compute), and an
//!   indirect argument read after also counts as a shader read.
//!   `VICTORY_GROUPS_SCOPED_EXACT` takes the title's scopes as they are, for
//!   a measure of what the widening costs.
//!
//! Anything not read here (a split barrier, sync "all", bits or kinds or
//! layouts the PC does not have, groups at no address, absurd counts) keeps
//! the UAV barrier, as before.

/// Barrier kinds: global, texture, buffer (`D3D12_BARRIER_TYPE`).
pub(crate) const KINDS: usize = 3;
const TEXTURE: u32 = 1;
/// Bytes of a barrier of each kind.
const STRIDES: [usize; KINDS] = [16, 64, 40];
/// More groups or barriers in one call than any title makes: not read.
const MOST_GROUPS: u32 = 256;
const MOST_BARRIERS: u32 = 4096;

// `D3D12_BARRIER_SYNC`.
const SYNC_ALL: u32 = 0x1;
const SYNC_DRAW: u32 = 0x2;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_VERTEX_SHADING: u32 = 0x8;
const SYNC_PIXEL_SHADING: u32 = 0x10;
const SYNC_COMPUTE_SHADING: u32 = 0x80;
const SYNC_RAYTRACING: u32 = 0x100;
const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
const SYNC_SPLIT: u32 = 0x8000_0000;
/// Every sync bit the host has: up to `CLEAR_UNORDERED_ACCESS_VIEW`
/// (0x8000), video (0x10_0000-0x40_0000), acceleration structures
/// (0x80_0000, 0x100_0000), and split.
const SYNC_KNOWN: u32 = 0xffff | 0x70_0000 | 0x180_0000 | SYNC_SPLIT;
/// Stages that run shaders (or the draw that runs them).
const SYNC_SHADERS: u32 = SYNC_DRAW
    | SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_EXECUTE_INDIRECT
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING;

// `D3D12_BARRIER_ACCESS`.
/// `COMMON`: every access the layout allows (for a global barrier, all).
const ACCESS_COMMON: u32 = 0;
const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_SHADER_RESOURCE: u32 = 0x80;
const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
const ACCESS_RT_READ: u32 = 0x4000;
const ACCESS_RT_WRITE: u32 = 0x8000;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
/// Every access bit the host has: up to video encode write (0x40_0000), and
/// no access.
const ACCESS_KNOWN: u32 = 0x7f_ffff | ACCESS_NO_ACCESS;

/// `D3D12_BARRIER_LAYOUT`: the highest the host has, and undefined.
const LAYOUT_MOST: u32 = 31;
const LAYOUT_UNDEFINED: u32 = u32::MAX;

/// One barrier's first four words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Scopes {
    pub(crate) sync_before: u32,
    pub(crate) sync_after: u32,
    pub(crate) access_before: u32,
    pub(crate) access_after: u32,
}

/// What a call's barriers ask to be waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    /// No barrier names earlier stages (no barriers, or every sync before is
    /// none): nothing to wait for.
    Nothing,
    /// One global barrier of these scopes orders all of them.
    Scoped(Scopes),
    /// Not read here (see the module's text): the UAV barrier on everything.
    Unknown(Why),
}

/// Why a call is [`Order::Unknown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// A kind, sync, access or layout the host does not have, or counts past
    /// [`MOST_GROUPS`] / [`MOST_BARRIERS`], or barriers at no address.
    Unread,
    /// A split barrier's half, or sync "all".
    SplitOrAll,
    /// Earlier stages, but no later one waits (every sync after none).
    NothingAfter,
}

/// A call's barriers, folded ([`fold`]).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Folded {
    /// The union of the scopes of the barriers that name stages, before and
    /// after.
    scopes: Scopes,
    /// An earlier or later access is `COMMON` (all).
    common: [bool; 2],
    /// A barrier names earlier, or later, stages.
    any: [bool; 2],
    unread: bool,
    split_or_all: bool,
}

impl Folded {
    /// Adds one barrier (texture barriers with their layouts).
    pub(crate) fn add(&mut self, s: Scopes, layouts: Option<[u32; 2]>) {
        let known = s.sync_before & !SYNC_KNOWN == 0
            && s.sync_after & !SYNC_KNOWN == 0
            && s.access_before & !ACCESS_KNOWN == 0
            && s.access_after & !ACCESS_KNOWN == 0
            && layouts.is_none_or(|l| l.iter().all(|&l| l <= LAYOUT_MOST || l == LAYOUT_UNDEFINED));
        self.unread |= !known;
        self.split_or_all |= (s.sync_before | s.sync_after) & (SYNC_SPLIT | SYNC_ALL) != 0;
        let sides = [(s.sync_before, s.access_before), (s.sync_after, s.access_after)];
        for (side, (sync, access)) in sides.into_iter().enumerate() {
            if sync == 0 {
                continue;
            }
            self.any[side] = true;
            let (into_sync, into_access) = if side == 0 {
                (&mut self.scopes.sync_before, &mut self.scopes.access_before)
            } else {
                (&mut self.scopes.sync_after, &mut self.scopes.access_after)
            };
            *into_sync |= sync;
            match access {
                ACCESS_COMMON => self.common[side] = true,
                ACCESS_NO_ACCESS => {}
                access => *into_access |= access,
            }
        }
    }

    /// What the barriers added ask for; `widened`: with our stand-ins'
    /// stages and accesses (the module's text).
    pub(crate) fn order(&self, widened: bool) -> Order {
        if self.unread {
            return Order::Unknown(Why::Unread);
        }
        if self.split_or_all {
            return Order::Unknown(Why::SplitOrAll);
        }
        if !self.any[0] {
            return Order::Nothing;
        }
        if !self.any[1] {
            return Order::Unknown(Why::NothingAfter);
        }
        let mut s = self.scopes;
        if widened {
            for sync in [&mut s.sync_before, &mut s.sync_after] {
                if *sync & (SYNC_SHADERS | SYNC_INDEX_INPUT) != 0 {
                    *sync |= SYNC_ALL_SHADING;
                }
            }
            if s.sync_after & SYNC_EXECUTE_INDIRECT != 0 || s.access_after & ACCESS_INDIRECT_ARGUMENT != 0 {
                s.sync_after |= SYNC_ALL_SHADING | SYNC_EXECUTE_INDIRECT;
                s.access_after |= ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT;
            }
            let sides = [(&mut s.sync_before, &mut s.access_before), (&mut s.sync_after, &mut s.access_after)];
            for (sync, access) in sides {
                if *access & ACCESS_RT_READ != 0 {
                    *access |= ACCESS_SHADER_RESOURCE;
                    *sync |= SYNC_ALL_SHADING;
                }
                if *access & ACCESS_RT_WRITE != 0 {
                    *access |= ACCESS_UNORDERED_ACCESS;
                    *sync |= SYNC_ALL_SHADING;
                }
            }
        }
        // A side with an access of every kind, or with stages but no access
        // named (a wait on stages alone): all of that side's accesses.
        for (side, access) in [&mut s.access_before, &mut s.access_after].into_iter().enumerate() {
            if self.common[side] || *access == 0 {
                *access = ACCESS_COMMON;
            }
        }
        Order::Scoped(s)
    }
}

/// The title's `count` barrier groups at `groups`, folded; `each` sees every
/// barrier read (kind, scopes, a texture's layouts), for the census.
///
/// # Safety
/// `groups` is null or the title's `count` groups, each naming its count of
/// barriers of its kind.
pub(crate) unsafe fn fold(count: u32, groups: *const u8, mut each: impl FnMut(usize, Scopes, Option<[u32; 2]>)) -> Folded {
    let mut folded = Folded::default();
    if count > MOST_GROUPS || (count > 0 && groups.is_null()) {
        folded.unread = true;
        return folded;
    }
    for g in 0..count as usize {
        // SAFETY: the caller's: 16-byte groups (kind, count, barriers).
        let (kind, n, barriers) = unsafe {
            let at = groups.add(g * 16);
            (
                at.cast::<u32>().read_unaligned(),
                at.add(4).cast::<u32>().read_unaligned(),
                at.add(8).cast::<*const u8>().read_unaligned(),
            )
        };
        let Some(&stride) = STRIDES.get(kind as usize) else {
            folded.unread = true;
            return folded;
        };
        if n > MOST_BARRIERS || (n > 0 && barriers.is_null()) {
            folded.unread = true;
            return folded;
        }
        for b in 0..n as usize {
            // SAFETY: the caller's: `n` barriers of `stride` bytes, whose first
            // four words are the scopes and a texture's next two its layouts.
            let (scopes, layouts) = unsafe {
                let at = barriers.add(b * stride);
                let w = at.cast::<[u32; 4]>().read_unaligned();
                let scopes = Scopes {
                    sync_before: w[0],
                    sync_after: w[1],
                    access_before: w[2],
                    access_after: w[3],
                };
                (scopes, (kind == TEXTURE).then(|| at.add(16).cast::<[u32; 2]>().read_unaligned()))
            };
            folded.add(scopes, layouts);
            each(kind as usize, scopes, layouts);
        }
    }
    folded
}

/// Whether a barrier group call that names no earlier stage records no wait
/// (`VICTORY_GROUPS_NOTHING_BEFORE=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs).
pub(crate) fn nothing_before() -> bool {
    crate::asked!("VICTORY_GROUPS_NOTHING_BEFORE")
}

/// Whether a barrier group call's wait is one global barrier of its scopes,
/// widened for our stand-ins (`VICTORY_GROUPS_SCOPED=1`: `Some(true)`), or of
/// its scopes as they are (`VICTORY_GROUPS_SCOPED_EXACT=1`: `Some(false)`),
/// instead of the UAV barrier on everything; `None` if neither (both off by
/// default; with `VICTORY_AB` naming them, on and off while the title runs).
/// Exact wins if both are on.
pub(crate) fn scoped() -> Option<bool> {
    if crate::asked!("VICTORY_GROUPS_SCOPED_EXACT") {
        Some(false)
    } else {
        crate::asked!("VICTORY_GROUPS_SCOPED").then_some(true)
    }
}

/// Whether this device takes enhanced barriers (read once).
fn enhanced() -> bool {
    use windows::Win32::Graphics::Direct3D12::{D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS12};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else {
            return false;
        };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    })
}

/// Records `s` as one global barrier of the enhanced kind into `list`: false
/// if the device or the list cannot (the caller records the UAV barrier).
///
/// # Safety
/// An open list.
pub(crate) unsafe fn record_scoped(list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList, s: Scopes) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BARRIER_ACCESS, D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_SYNC, D3D12_BARRIER_TYPE_GLOBAL,
        D3D12_GLOBAL_BARRIER, ID3D12GraphicsCommandList7,
    };
    use windows::core::Interface;
    if !enhanced() {
        return false;
    }
    let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() else {
        return false;
    };
    let all = [D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC(s.sync_before as i32),
        SyncAfter: D3D12_BARRIER_SYNC(s.sync_after as i32),
        AccessBefore: D3D12_BARRIER_ACCESS(s.access_before as i32),
        AccessAfter: D3D12_BARRIER_ACCESS(s.access_after as i32),
    }];
    // SAFETY: the caller's; the barrier outlives the call.
    unsafe {
        list.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
        }]);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(sync_before: u32, sync_after: u32, access_before: u32, access_after: u32) -> Scopes {
        Scopes {
            sync_before,
            sync_after,
            access_before,
            access_after,
        }
    }

    #[test]
    fn no_barriers_and_nothing_earlier_order_nothing() {
        assert_eq!(Folded::default().order(true), Order::Nothing);
        let mut f = Folded::default();
        // A texture first used: undefined layout, no earlier stage or access.
        f.add(scopes(0, SYNC_PIXEL_SHADING, ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE), Some([LAYOUT_UNDEFINED, 6]));
        f.add(scopes(0, SYNC_COMPUTE_SHADING, ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS), None);
        assert_eq!(f.order(false), Order::Nothing);
        assert_eq!(f.order(true), Order::Nothing);
    }

    #[test]
    fn one_earlier_stage_keeps_the_wait() {
        let mut f = Folded::default();
        f.add(scopes(0, SYNC_PIXEL_SHADING, ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE), Some([LAYOUT_UNDEFINED, 6]));
        f.add(scopes(SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE), None);
        assert_eq!(
            f.order(false),
            Order::Scoped(scopes(
                SYNC_COMPUTE_SHADING,
                SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING,
                ACCESS_UNORDERED_ACCESS,
                ACCESS_SHADER_RESOURCE
            ))
        );
        let Order::Scoped(w) = f.order(true) else { panic!() };
        assert_eq!(w.sync_before, SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING);
        assert_eq!(w.sync_after, SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING);
    }

    #[test]
    fn indirect_arguments_after_count_as_shader_reads_when_widened() {
        let mut f = Folded::default();
        f.add(scopes(SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT, ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT), None);
        let Order::Scoped(w) = f.order(true) else { panic!() };
        assert_eq!(w.sync_after & SYNC_ALL_SHADING, SYNC_ALL_SHADING);
        assert_eq!(w.access_after, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE);
        let Order::Scoped(x) = f.order(false) else { panic!() };
        assert_eq!(x.sync_after, SYNC_EXECUTE_INDIRECT);
    }

    #[test]
    fn common_access_stays_every_access() {
        let mut f = Folded::default();
        f.add(scopes(SYNC_COMPUTE_SHADING, SYNC_DRAW, ACCESS_COMMON, ACCESS_SHADER_RESOURCE), None);
        let Order::Scoped(w) = f.order(false) else { panic!() };
        assert_eq!(w.access_before, ACCESS_COMMON);
        assert_eq!(w.access_after, ACCESS_SHADER_RESOURCE);
    }

    #[test]
    fn what_is_not_read_keeps_the_full_wait() {
        let mut f = Folded::default();
        f.add(scopes(SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON), None);
        assert_eq!(f.order(true), Order::Unknown(Why::SplitOrAll));
        let mut f = Folded::default();
        f.add(scopes(0x4000_0000, SYNC_DRAW, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE), None);
        assert_eq!(f.order(true), Order::Unknown(Why::Unread));
        let mut f = Folded::default();
        f.add(scopes(SYNC_DRAW, SYNC_DRAW, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE), Some([3, 77]));
        assert_eq!(f.order(true), Order::Unknown(Why::Unread));
        let mut f = Folded::default();
        f.add(scopes(SYNC_COMPUTE_SHADING, 0, ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS), None);
        assert_eq!(f.order(true), Order::Unknown(Why::NothingAfter));
    }

    fn put(into: &mut [u8], at: usize, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            into[at + i * 4..at + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    #[test]
    fn groups_are_read_from_memory() {
        // A buffer barrier (40 bytes), then two texture barriers (64 bytes).
        let mut buffers = [0u8; 40];
        put(&mut buffers, 0, &[SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);
        let mut textures = [0u8; 128];
        put(&mut textures, 0, &[0, SYNC_PIXEL_SHADING, ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE, LAYOUT_UNDEFINED, 6]);
        put(&mut textures, 64, &[0x40, SYNC_PIXEL_SHADING, 0x8, ACCESS_SHADER_RESOURCE, 2, 6]);
        let mut groups = [0u8; 32];
        put(&mut groups, 0, &[2, 1]);
        groups[8..16].copy_from_slice(&(buffers.as_ptr() as u64).to_le_bytes());
        put(&mut groups, 16, &[1, 2]);
        groups[24..32].copy_from_slice(&(textures.as_ptr() as u64).to_le_bytes());
        let mut seen = Vec::new();
        // SAFETY: two groups, their barriers above.
        let f = unsafe { fold(2, groups.as_ptr(), |kind, s, layouts| seen.push((kind, s, layouts))) };
        assert_eq!(seen.iter().map(|s| s.0).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!(seen[2].2, Some([2, 6]));
        assert_eq!(
            f.order(false),
            Order::Scoped(scopes(
                SYNC_COMPUTE_SHADING | 0x40,
                SYNC_COMPUTE_SHADING | SYNC_PIXEL_SHADING,
                ACCESS_UNORDERED_ACCESS | 0x8,
                ACCESS_SHADER_RESOURCE
            ))
        );
        // SAFETY: no groups at all.
        assert_eq!(unsafe { fold(1, std::ptr::null(), |_, _, _| {}) }.order(true), Order::Unknown(Why::Unread));
    }
}
