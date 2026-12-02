//! Diagnostics: the barriers recorded into host lists, per frame, by kind and
//! by place, and the title's barrier groups by shape (`crate::list::groups`).
//!
//! What it answers: how many times a frame the card is made to wait for its
//! earlier work, for whom (the title's barrier groups, pipeline syncs and
//! state barriers, our uses of title textures, copies at their place, the
//! indirect clamps and launches), and how many of those waits the title's
//! own scopes would let go or narrow (`VICTORY_GROUPS_NOTHING_BEFORE`,
//! `VICTORY_GROUPS_SCOPED`): the "would" counts are kept whatever the
//! switches say, so one run shows what they could do. Uses of a texture
//! already in the state asked for record nothing and are counted apart:
//! they cost the recording thread a lookup, not the card a wait.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::list::Use;
use crate::list::groups::{KINDS, Order, Scopes, Why};
use crate::striped::Striped;

/// Counters, per frame in [`line`].
#[derive(Clone, Copy)]
pub(crate) enum C {
    /// The title's state barrier calls (`ResourceBarrier`), and in them:
    /// transitions recorded, transitions to the state the texture is in
    /// (none recorded), split barrier first halves (none recorded), UAV
    /// barriers, aliasing barriers, and calls naming a buffer (a UAV
    /// barrier on everything added).
    TitleCalls,
    TitleMoved,
    TitleThere,
    TitleSplit,
    TitleUav,
    TitleAlias,
    TitleBuffers,
    /// The title's barrier group calls, then what was recorded for them: the
    /// UAV barrier on everything, nothing, one global barrier of their
    /// scopes; and the scoped calls the device or list could not take.
    Groups,
    GroupsFull,
    GroupsNone,
    GroupsScoped,
    GroupsNoEnhanced,
    /// What the calls' barriers allow, whatever the switches: nothing to
    /// wait for, a scoped wait, or not read (unknown, split or "all",
    /// nothing after).
    WouldNone,
    WouldScoped,
    WouldUnread,
    WouldSplitOrAll,
    WouldNothingAfter,
    /// Pipeline syncs (each a UAV barrier on everything).
    Syncs,
    /// Our waits for every earlier write: around copies at their place
    /// (`host::place`), before mesh launches (`crate::launch`).
    PlaceWaits,
    LaunchWaits,
}
const COUNTERS: usize = C::LaunchWaits as usize + 1;
static COUNTS: [Striped; COUNTERS] = [const { Striped::new() }; COUNTERS];

/// Title barriers by kind (global, texture, buffer).
static KIND_COUNTS: [Striped; KINDS] = [const { Striped::new() }; KINDS];

/// Uses of title textures ([`Use`]): transitions recorded, and calls that
/// found the texture in the state asked for.
const USES: usize = Use::Upload as usize + 1;
static USED: [[Striped; 2]; USES] = [const { [const { Striped::new() }; 2] }; USES];

/// A title barrier's shape: kind, scopes, and a texture's layouts.
type Shape = (u8, Scopes, [u32; 2]);
static SHAPES: Mutex<Option<HashMap<Shape, u64>>> = Mutex::new(None);
/// Pipeline syncs by `(flags, control)`.
static SYNCS: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);

pub(crate) fn add(c: C, n: u64) {
    COUNTS[c as usize].add(n);
}

/// Whether the title's barrier groups and pipeline syncs are read and
/// counted by shape (`VICTORY_BARRIER_CENSUS=1`; off by default;
/// `crate::asked!`, so `VICTORY_AB` can flip it in a run). The shapes take a
/// lock and a map for each of the ~4,400 barriers a frame, on the title's
/// recording threads; the counts by kind and place above cost a striped add
/// and stay on.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_BARRIER_CENSUS")
}

/// A use of a title texture: `moved` if a transition was recorded.
pub(crate) fn used(how: Use, moved: bool) {
    USED[how as usize][usize::from(!moved)].add(1);
}

/// One barrier group call's barriers (kind, scopes, a texture's layouts) and
/// what they allow (`order`, widened).
pub(crate) fn groups(barriers: &[(usize, Scopes, Option<[u32; 2]>)], order: Order) {
    add(C::Groups, 1);
    add(
        match order {
            Order::Nothing => C::WouldNone,
            Order::Scoped(_scopes) => C::WouldScoped,
            Order::Unknown(Why::Unread) => C::WouldUnread,
            Order::Unknown(Why::SplitOrAll) => C::WouldSplitOrAll,
            Order::Unknown(Why::NothingAfter) => C::WouldNothingAfter,
        },
        1,
    );
    if barriers.is_empty() {
        return;
    }
    let mut shapes = SHAPES.lock().unwrap_or_else(|e| e.into_inner());
    let shapes = shapes.get_or_insert_with(HashMap::new);
    for &(kind, scopes, layouts) in barriers {
        KIND_COUNTS[kind.min(KINDS - 1)].add(1);
        let shape = (kind as u8, scopes, layouts.unwrap_or_default());
        if let Some(n) = shapes.get_mut(&shape) {
            *n += 1;
        } else if shapes.len() < 4096 {
            shapes.insert(shape, 1);
        }
    }
}

/// A pipeline sync of `(flags, control)`.
pub(crate) fn sync(flags: u32, control: u32) {
    add(C::Syncs, 1);
    let mut syncs = SYNCS.lock().unwrap_or_else(|e| e.into_inner());
    let syncs = syncs.get_or_insert_with(HashMap::new);
    if let Some(n) = syncs.get_mut(&(flags, control)) {
        *n += 1;
    } else if syncs.len() < 256 {
        syncs.insert((flags, control), 1);
    }
}

/// Names of the bits set in `bits`, from `names` (bit i: `names[i]`), the
/// others in hex.
fn named(bits: u32, names: &[&str]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut rest = bits;
    for (i, name) in names.iter().enumerate() {
        if bits & (1 << i) != 0 && !name.is_empty() {
            out.push((*name).to_string());
            rest &= !(1 << i);
        }
    }
    if rest != 0 {
        out.push(format!("{rest:#x}"));
    }
    if out.is_empty() { "-".to_string() } else { out.join("|") }
}

const SYNC_NAMES: [&str; 25] = [
    "ALL", "DRAW", "INDEX", "VS", "PS", "DS", "RT", "CS", "RAYS", "COPY", "RESOLVE", "INDIRECT", "SHADING", "NON_PS",
    "POSTBUILD", "CLEAR_UAV", "", "", "", "", "VDEC", "VPROC", "VENC", "AS_BUILD", "AS_COPY",
];
const ACCESS_NAMES: [&str; 17] = [
    "VB", "CB", "IB", "RT", "UAV", "DS_W", "DS_R", "SRV", "SO", "ARGS", "COPY_D", "COPY_S", "RES_D", "RES_S", "AS_R",
    "AS_W", "VRS",
];

fn access(bits: u32) -> String {
    match bits {
        0 => "COMMON".to_string(),
        0x8000_0000 => "NONE".to_string(),
        bits => named(bits, &ACCESS_NAMES),
    }
}

/// The per-frame lines.
pub(crate) fn line(frames: f64) {
    let c: Vec<f64> = COUNTS.iter().map(|s| s.take() as f64 / frames).collect();
    let k: Vec<f64> = KIND_COUNTS.iter().map(|s| s.take() as f64 / frames).collect();
    let g = |x: C| c[x as usize];
    tracing::info!(
        "barriers per frame, the title's: {:.0} barrier group calls ({:.0} global, {:.0} texture, {:.0} buffer barriers in them) \
         recorded as {:.0} UAV barriers on everything, {:.0} nothing, {:.0} scoped global barriers ({:.0} scoped asked but \
         the device or list took none); their barriers allow: {:.0} nothing to wait for, {:.0} a scoped wait, {:.0} not read, \
         {:.0} split or sync all, {:.0} nothing after (VICTORY_GROUPS_NOTHING_BEFORE {}, VICTORY_GROUPS_SCOPED {}); \
         {:.0} pipeline syncs; {:.0} state barrier calls: {:.0} transitions recorded, {:.0} none (the state already there, or \
         no host texture), {:.0} split \
         first halves, {:.0} UAV, {:.0} aliasing, {:.0} naming buffers (a UAV barrier on everything each)",
        g(C::Groups),
        k[0],
        k[1],
        k[2],
        g(C::GroupsFull),
        g(C::GroupsNone),
        g(C::GroupsScoped),
        g(C::GroupsNoEnhanced),
        g(C::WouldNone),
        g(C::WouldScoped),
        g(C::WouldUnread),
        g(C::WouldSplitOrAll),
        g(C::WouldNothingAfter),
        u8::from(crate::list::groups::nothing_before()),
        match crate::list::groups::scoped() {
            None => "off",
            Some(true) => "widened",
            Some(false) => "exact",
        },
        g(C::Syncs),
        g(C::TitleCalls),
        g(C::TitleMoved),
        g(C::TitleThere),
        g(C::TitleSplit),
        g(C::TitleUav),
        g(C::TitleAlias),
        g(C::TitleBuffers),
    );
    let used: Vec<String> = Use::ALL
        .iter()
        .map(|&u| {
            let [moved, there] = &USED[u as usize];
            format!("{u:?} {:.0}/{:.0}", moved.take() as f64 / frames, there.take() as f64 / frames)
        })
        .collect();
    tracing::info!(
        "barriers per frame, ours: title textures moved to the state a use needs (transitions recorded / uses that found it \
         there): {}; waits for everything around copies at their place {:.0}, before mesh launches {:.0} (the indirect \
         clamps' are in the waits line above)",
        used.join(", "),
        g(C::PlaceWaits),
        g(C::LaunchWaits),
    );
    let shapes = SHAPES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let mut shapes: Vec<_> = shapes.into_iter().collect();
    shapes.sort_unstable_by_key(|s| std::cmp::Reverse(s.1));
    for ((kind, s, layouts), n) in shapes.into_iter().take(12) {
        tracing::info!(
            "  title barriers of one shape per frame: {:.1} {} sync {} -> {}, access {} -> {}{}",
            n as f64 / frames,
            ["global", "texture", "buffer"].get(usize::from(kind)).unwrap_or(&"?"),
            named(s.sync_before, &SYNC_NAMES),
            named(s.sync_after, &SYNC_NAMES),
            access(s.access_before),
            access(s.access_after),
            if kind == 1 { format!(", layout {} -> {}", layouts[0] as i32, layouts[1] as i32) } else { String::new() },
        );
    }
    let syncs = SYNCS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let mut syncs: Vec<_> = syncs.into_iter().collect();
    syncs.sort_unstable_by_key(|s| std::cmp::Reverse(s.1));
    let syncs: Vec<String> =
        syncs.iter().take(8).map(|((flags, control), n)| format!("{:.1} of {flags:#x}/{control:#x}", *n as f64 / frames)).collect();
    if !syncs.is_empty() {
        tracing::info!("  pipeline syncs per frame by flags/control: {}", syncs.join(", "));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bits_are_named() {
        assert_eq!(super::named(0x80 | 0x10, &super::SYNC_NAMES), "PS|CS");
        assert_eq!(super::named(0x4_0000, &super::SYNC_NAMES), "0x40000");
        assert_eq!(super::access(0), "COMMON");
        assert_eq!(super::access(0x90), "UAV|SRV");
    }
}
