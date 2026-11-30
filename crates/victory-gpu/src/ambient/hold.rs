//! Holds of the reflections the title resolves, while its rays find nothing
//! (the stand-in on, `crate::ambient`).
//!
//! `VICTORY_AMBIENT_SPECULAR` puts the estimate in right after `CS_RayMiss`,
//! and it runs (about 200 dispatches every ten seconds of a played session,
//! none without a depth). Yet indoors glossy surfaces (a phone's screen, a
//! varnished table, wooden floors, eyes) stayed blown out white with a
//! sparkly grain, while out of doors was right. The light enters after the
//! miss stage: in the reflections' temporal resolves, and in the history
//! they keep, which holds the sky's value. Even with all the miss output
//! zeroed the glow stayed (Ahyildiz, trustno1-coder/VIctory-NVIDIA #818, on
//! an RTX 5080). So what follows acts after those programs.
//!
//! Each part has a switch of its own, off unless set (they are to be judged
//! by eye indoors). In diagnostics builds `VICTORY_AB` naming a switch turns
//! it on and off while the title runs (`crate::ab`; in its on phases the
//! value set, or the one given below): one view with and without it. A
//! program takes a part's role only when its switch is set or named so, and
//! the part's pass is made only then: with the switches unset nothing of
//! this runs or is made.
//!
//! - `VICTORY_AMBIENT_REFLECT=<n>` ([`Role::Reflect`]): right after the
//!   reflections' temporal resolves (`VICTORY_AMBIENT_REFLECT_IN=<text>[,<text>]`,
//!   texts in the programs' names; unset: [`REFLECT_IN`]) each texel of the
//!   image they write (R9G9B9E5 in R32_UINT, at [`REFLECTIONS`]) is held to
//!   no more than `n` times the light around it: the estimate's means at the
//!   four points about it, with a fifth of the room's slow mean (as the
//!   diffuse light has it), or the constant stand-in's level. Hue kept.
//!   `VICTORY_AB` on phases: `n` as set, else 1.
//!
//!   Not after a dispatch that may have run nothing (TaynanGT): a
//!   direct one of no groups, or an indirect one whose count the card reads
//!   (it may be 0). The resolve then writes nothing, and the hold would
//!   rewrite what the image held before. An indirect one without a count is
//!   followed whatever groups its records ask for (not known here).
//!
//!   From trustno1-coder/VIctory-NVIDIA PR #818 (Ahyildiz, closed unmerged
//!   for conflicts), itself from TaynanGT
//!   (CowboyBingus), from Serph91P's avatarmanz/VIctory-7900XTX #314
//!   (6c7e3a87); the idea and the switch's name are beloooo's
//!   (VIctory-Belobug-AMD 44dcd437); GPL-3.0-or-later. Also taken by
//!   KyleS98/VIctory-Neo 3aca295c24 (its launcher sets 1, cfecf3562d) and
//!   kylepelham/El1xr PR #111 (the default names, the hold's image looked
//!   for at its places only). Their evidence, indoors, the hold at 1 against
//!   none: on an RTX 4070 Ti SUPER the median 8-bit luma of a floor patch
//!   212 -> 96 (Yoshi-233); on an RTX 5070 Ti a floor patch 180 -> 48 and a
//!   table 248 -> 32, frame time 57.9 -> 57.7 ms (cxy0072019-sketch); on an
//!   RTX 3090 Ti a terrarium's white box, a white table top and a bluish
//!   white wooden floor gone, the deck outside the same but for a glass door
//!   (KyleS98). No frame time difference measured anywhere.
//!
//! - `VICTORY_REFLECT_MOST=<f>` ([`Role::History`]): right after
//!   `CS_UpdateHistory` (the reflections' history, R9G9B9E5 in R32_UINT at
//!   [`HISTORY`]) a colour whose brightest channel is more than twice its
//!   grey (its luma) is pulled towards that grey (all the way at four times),
//!   and each texel is held to no more than `f` times the room's slow mean
//!   (one level for the picture, at least 0.05). `VICTORY_AB` on phases: `f`
//!   as set, else 0.5 (maren-halv/VIctory-DXR 6c30d58's value, which
//!   another fork's launcher sets).
//!
//!   The title dispatches `CS_UpdateHistory` indirectly: another fork's guard,
//!   hooked on direct dispatches alone, never ran (no line of it in any log)
//!   until NotRexed's change hooked the indirect ones too. It is
//!   followed after a count buffer too (as there): if the count was 0 the
//!   image holds the history already held, which the cap leaves as it is.
//!   Not after a direct dispatch of no groups. Their evidence: in the
//!   house, at 0.5 on and off by turns of 3 s in one run, the oily white
//!   sheen of the wooden floors and the white glow of eyes gone; the water
//!   and sky outdoors the same either way. From NotRexed and the guard before it in that fork's
//!   `ambient.rs`, GPL-3.0-or-later.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use super::{Role, Set, Views};
use crate::host::HostList;

/// The reflections' temporal resolves when `VICTORY_AMBIENT_REFLECT_IN` is
/// unset (the water's is left alone).
const REFLECT_IN: &str = "CS_TemporalResolve2_Opaque,CS_TemporalResolve1_Alpha";

/// Where those resolves write the reflections: the first of these places
/// that holds a 2D image of R32_UINT (the opaque surfaces' resolve has it at
/// the first, the transparent ones' at the second).
const REFLECTIONS: [(u8, u32); 2] = [(1, 128), (1, 136)];

/// The program that keeps the reflections' history (not
/// `CS_BilateralBlurAndUpdateHistory_`), and where it keeps them (R32_UINT
/// holding R9G9B9E5; the place lepotane measured, as another fork
/// has it).
const HISTORY_PROGRAM: &[u8] = b"CS_UpdateHistory_";
const HISTORY: (u8, u32) = (1, 40);

/// Where the image of a hold may be: root parameter and place in its table,
/// in dwords, the first that holds a 2D R32_UINT image taken (`crate::draw`).
pub(crate) fn hold_places(role: Role) -> &'static [(u8, u32)] {
    match role {
        Role::Reflect => &REFLECTIONS,
        Role::History => &[HISTORY],
        _ => &[],
    }
}

/// A positive number, or `None`.
fn positive(set: &str) -> Option<f32> {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0)
}

/// Texts separated by commas, the empty ones left out.
fn names(set: &str) -> Vec<String> {
    set.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// The number `VICTORY_AB` gives `name` among the switches it turns on and
/// off, if it names it (diagnostics builds; never otherwise).
pub(super) fn ab_bit(name: &str) -> Option<u32> {
    #[cfg(feature = "diagnostics")]
    {
        crate::ab::bit(name)
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = name;
        None
    }
}

/// Whether `VICTORY_AB`'s switch of that number is on now.
fn ab_on(bit: u32) -> bool {
    #[cfg(feature = "diagnostics")]
    {
        crate::ab::on(bit)
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = bit;
        false
    }
}

/// What a switch of a multiple is now: `set` (the variable's value), unless
/// `VICTORY_AB` names it (`bit`), then `set` or `default` in its on phases
/// and nothing in its off ones.
fn now(set: Option<f32>, bit: Option<u32>, default: f32) -> Option<f32> {
    match bit {
        Some(bit) => ab_on(bit).then_some(set.unwrap_or(default)),
        None => set,
    }
}

/// `VICTORY_AMBIENT_REFLECT` as set, and its number in `VICTORY_AB`.
fn reflect_set() -> (Option<f32>, Option<u32>) {
    static SET: OnceLock<(Option<f32>, Option<u32>)> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = (
            positive(&std::env::var("VICTORY_AMBIENT_REFLECT").unwrap_or_default()),
            ab_bit("VICTORY_AMBIENT_REFLECT"),
        );
        if set != (None, None) {
            tracing::info!(
                held = ?set.0,
                ab = set.1.is_some(),
                names = ?reflect_names(),
                "reflections held after their temporal resolves to a multiple of the light around \
                 (VICTORY_AMBIENT_REFLECT, VICTORY_AMBIENT_REFLECT_IN)"
            );
        }
        set
    })
}

/// The multiple the reflections are held to now, if they are
/// (`VICTORY_AMBIENT_REFLECT`; with `VICTORY_AB` naming it, 1 unless set).
fn reflect() -> Option<f32> {
    let (set, bit) = reflect_set();
    now(set, bit, 1.0)
}

/// `VICTORY_REFLECT_MOST` as set, and its number in `VICTORY_AB`.
fn most_set() -> (Option<f32>, Option<u32>) {
    static SET: OnceLock<(Option<f32>, Option<u32>)> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = (
            positive(&std::env::var("VICTORY_REFLECT_MOST").unwrap_or_default()),
            ab_bit("VICTORY_REFLECT_MOST"),
        );
        if set != (None, None) {
            tracing::info!(
                most = ?set.0,
                ab = set.1.is_some(),
                "the reflections' history held after CS_UpdateHistory to a multiple of the room's mean, \
                 colours far from grey pulled towards it (VICTORY_REFLECT_MOST)"
            );
        }
        set
    })
}

/// The multiple of the room's mean the reflections' history is held to now,
/// if it is (`VICTORY_REFLECT_MOST`; with `VICTORY_AB` naming it, 0.5
/// unless set).
fn reflect_most() -> Option<f32> {
    let (set, bit) = most_set();
    now(set, bit, 0.5)
}

/// Whether the history's hold is to be made: its switch set, or named by
/// `VICTORY_AB`.
pub(super) fn history_made() -> bool {
    most_set() != (None, None)
}

/// The multiple the hold of `role` holds its image to now, if it is on.
fn multiple(role: Role) -> Option<f32> {
    match role {
        Role::Reflect => reflect(),
        Role::History => reflect_most(),
        _ => None,
    }
}

/// The texts naming the reflections' resolves (`VICTORY_AMBIENT_REFLECT_IN`,
/// else [`REFLECT_IN`]).
fn reflect_names() -> &'static [String] {
    static SET: OnceLock<Vec<String>> = OnceLock::new();
    SET.get_or_init(|| {
        let given = names(&std::env::var("VICTORY_AMBIENT_REFLECT_IN").unwrap_or_default());
        if given.is_empty() { names(REFLECT_IN) } else { given }
    })
}

/// A hold's role for a program, by its name in the container (after the
/// other roles: no text given takes one of theirs). Only while that hold may
/// run in this process (its switch set, or named by `VICTORY_AB`).
pub(super) fn role(container: &[u8]) -> Option<Role> {
    let reflect_in: &[String] = if reflect_made() { reflect_names() } else { &[] };
    role_in(container, reflect_in, history_made())
}

/// [`role`], with the texts that name the reflections' resolves, and whether
/// the history's program is looked for.
fn role_in(container: &[u8], reflect_in: &[String], history: bool) -> Option<Role> {
    let has = |name: &[u8]| !name.is_empty() && container.windows(name.len()).any(|w| w == name);
    if reflect_in.iter().any(|name| has(name.as_bytes())) {
        Some(Role::Reflect)
    } else if history && has(HISTORY_PROGRAM) {
        Some(Role::History)
    } else {
        None
    }
}

/// Whether the hold's pass is to be made: its switch set, or named by
/// `VICTORY_AB`.
pub(super) fn reflect_made() -> bool {
    reflect_set() != (None, None)
}

/// How the title dispatched a program a hold follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    /// `Dispatch` of some groups.
    Direct,
    /// `Dispatch` of no groups: it wrote nothing.
    Empty,
    /// `ExecuteIndirect` without a count buffer.
    Indirect,
    /// `ExecuteIndirect` with a count buffer, which the card reads: the
    /// count may be 0, and the program may have written nothing.
    Counted,
}

fn way(groups: Option<[u32; 3]>, counted: bool) -> Way {
    match groups {
        Some(groups) if groups.contains(&0) => Way::Empty,
        Some(_) => Way::Direct,
        None if counted => Way::Counted,
        None => Way::Indirect,
    }
}

/// Whether a hold of `role` follows a dispatch so made. Not after one that
/// wrote nothing (no groups), and the resolves' hold not after one that may
/// have (a count the card reads): it would rewrite what the image held before
/// (TaynanGT). The history's is (as another fork follows every
/// indirect dispatch of it): its image then holds the history already held,
/// which the cap leaves as it was.
fn follows(role: Role, way: Way) -> bool {
    match way {
        Way::Direct | Way::Indirect => true,
        Way::Empty => false,
        Way::Counted => role == Role::History,
    }
}

/// Whether the hold of `role` follows a dispatch of `groups` (a direct one;
/// an indirect one of no records is given as one of no groups) or an
/// indirect one (`None`) with a count buffer or not (`counted`). The first
/// of each way a role comes is said once, while its hold is on.
pub(crate) fn hold_follows(role: Role, groups: Option<[u32; 3]>, counted: bool) -> bool {
    let way = way(groups, counted);
    let follows = follows(role, way);
    if multiple(role).is_some() {
        static SAID: AtomicU32 = AtomicU32::new(0);
        let bit = 1u32 << (4 * u32::from(role != Role::Reflect) + way as u32);
        if SAID.fetch_or(bit, Relaxed) & bit == 0 {
            tracing::info!(?role, ?way, held_after = follows, "a program a hold of the reflections follows, dispatched so (said once)");
        }
    }
    follows
}

/// Holds recorded since the start, by role.
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// After a program of a hold's role (`role.holds_image()`), in `list` with
/// the program's view heap set: its image (`views.image`) held. Replaces the
/// list's compute root signature and pipeline; false if it recorded nothing
/// (the hold off now, its pass not made, or no light around kept yet).
pub(super) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    let Some(pass) = super::pass() else {
        return false;
    };
    let pso = match role {
        Role::Reflect => &pass.hold,
        Role::History => &pass.history,
        _ => return false,
    };
    let (Some(pso), Some(most)) = (pso, multiple(role)) else {
        return false;
    };
    // The light around: the room's slow mean, and for the resolves' hold
    // the points about each texel (gathered by either stand-in), or the
    // constant's level.
    let constant = match super::set() {
        Set::Constant(level) => level,
        _ => 0.0,
    };
    let points = role == Role::Reflect && constant == 0.0;
    if !super::KEPT.load(Relaxed) || (points && !super::GATHERED.load(Relaxed)) {
        return false;
    }
    let n = HELD[usize::from(role != Role::Reflect)].fetch_add(1, Relaxed) + 1;
    if n == 1 || n.is_multiple_of(5000) {
        tracing::info!(?role, n, most, size = ?views.size, "reflections held after their program, since the start");
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let mut words = [0u32; super::WORDS];
    words[1] = constant.to_bits();
    words[6] = views.size[0];
    words[7] = views.size[1];
    words[9] = most.to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the pass reads no depth (no table is given for
    // it, as for the keep); buffers the list keeps.
    unsafe {
        super::uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, super::WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(pso);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        super::uav_barrier(l);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // The passes' arithmetic written again here, so that its rules are
    // tested; `the_passes_have_this_arithmetic` holds them to the source.

    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

    fn luma(c: [f32; 3]) -> f32 {
        c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
    }

    /// R9G9B9E5 in 32 bits, as the passes' `unpack`.
    fn unpack(v: u32) -> [f32; 3] {
        let scale = 2f32.powi((v >> 27) as i32 - 24);
        [(v & 511) as f32 * scale, ((v >> 9) & 511) as f32 * scale, ((v >> 18) & 511) as f32 * scale]
    }

    /// As the passes' `pack`.
    fn pack(c: [f32; 3]) -> u32 {
        let c = c.map(|v| v.clamp(0.0, 65408.0));
        let top = c[0].max(c[1]).max(c[2]);
        let mut e = (top.max(1e-9).log2().floor() as i32 + 16).clamp(0, 31);
        let mut scale = 2f32.powi(24 - e);
        if top * scale >= 511.5 {
            e = (e + 1).min(31);
            scale = 2f32.powi(24 - e);
        }
        let m = c.map(|v| ((v * scale + 0.5) as u32).min(511));
        m[0] | (m[1] << 9) | (m[2] << 18) | ((e as u32) << 27)
    }

    /// The light around a texel as the hold takes it: the four points'
    /// means by their bilinear weights, with a fifth of the room's mean.
    fn around(points: [[f32; 3]; 4], weights: [f32; 4], mean: [f32; 3]) -> [f32; 3] {
        let mut sum = [0.0f32; 3];
        for (p, w) in points.iter().zip(weights) {
            for (s, v) in sum.iter_mut().zip(p) {
                *s += w * v;
            }
        }
        std::array::from_fn(|i| sum[i] + (mean[i] - sum[i]) * 0.2)
    }

    /// The hold of one texel at `most` times the light around: the texel
    /// written, or `None` where it is left as it was.
    fn held(texel: u32, most: f32, around: [f32; 3]) -> Option<u32> {
        let top = most * luma(around);
        let c = unpack(texel);
        let has = luma(c);
        (has > top).then(|| pack(c.map(|v| v * (top / has.max(1e-9)))))
    }

    /// The history's hold of one texel (`VICTORY_REFLECT_MOST`): the texel
    /// written, or `None` where it is left as it was.
    fn history(texel: u32, most: f32, mean: [f32; 3]) -> Option<u32> {
        let mut c = unpack(texel);
        let y = luma(c);
        let peak = c[0].max(c[1]).max(c[2]);
        let grey = ((peak / y.max(1e-6) - 2.0) * 0.5).clamp(0.0, 1.0);
        let cap = most * luma(mean).max(0.05);
        if grey <= 0.0 && y <= cap {
            return None;
        }
        c = c.map(|v| v + (y - v) * grey);
        if y > cap {
            c = c.map(|v| v * (cap / y));
        }
        Some(pack(c))
    }

    fn close(a: f32, b: f32, share: f32) -> bool {
        (a - b).abs() <= share * a.abs().max(b.abs()).max(1e-6)
    }

    #[test]
    fn switches_parse() {
        assert_eq!(positive(""), None);
        assert_eq!(positive("off"), None);
        assert_eq!(positive("0"), None);
        assert_eq!(positive("-1"), None);
        assert_eq!(positive("nan"), None);
        assert_eq!(positive(" 1.5 "), Some(1.5));
        assert!(names(" , ,").is_empty());
        assert_eq!(names("Ab, Cd ,"), ["Ab", "Cd"]);
        assert_eq!(names(REFLECT_IN), ["CS_TemporalResolve2_Opaque", "CS_TemporalResolve1_Alpha"]);
        // Without `VICTORY_AB`: as set. With it: on phases as set, or the
        // default; off phases nothing.
        assert_eq!(now(Some(2.0), None, 1.0), Some(2.0));
        assert_eq!(now(None, None, 1.0), None);
    }

    #[test]
    fn programs_by_name() {
        let given = names(REFLECT_IN);
        let opaque = b"..CS_TemporalResolve2_Opaque_FrameStatistics_357e0818_Wrapped..";
        assert_eq!(role_in(opaque, &given, false), Some(Role::Reflect));
        assert_eq!(role_in(b"..CS_TemporalResolve1_Alpha_68979fba_Wrapped..", &given, true), Some(Role::Reflect));
        assert_eq!(role_in(b"..CS_TemporalResolve2_Water_357e0818_Wrapped..", &given, true), None);
        assert_eq!(role_in(b"..CS_TemporalResolve1_Alpha_68979fba..", &[], true), None);
        assert_eq!(role_in(b"..anything..", &[String::new()], true), None);
        let history = b"..CS_UpdateHistory_e877ef6e_Wrapped..";
        assert_eq!(role_in(history, &[], true), Some(Role::History));
        assert_eq!(role_in(history, &given, false), None);
        assert_eq!(role_in(b"..CS_BilateralBlurAndUpdateHistory_e877ef6e_Wrapped..", &[], true), None);
        // Unset and not named by `VICTORY_AB` (the tests' environment): no
        // program takes either role.
        if !reflect_made() && !history_made() {
            assert_eq!(role(opaque), None);
            assert_eq!(role(history), None);
        }
    }

    #[test]
    fn holds_follow_dispatches_that_wrote() {
        assert_eq!(way(Some([4, 2, 1]), false), Way::Direct);
        assert_eq!(way(Some([4, 0, 1]), false), Way::Empty);
        assert_eq!(way(Some([4, 2, 0]), true), Way::Empty);
        assert_eq!(way(None, false), Way::Indirect);
        assert_eq!(way(None, true), Way::Counted);
        assert!(follows(Role::Reflect, Way::Direct));
        assert!(follows(Role::Reflect, Way::Indirect));
        assert!(!follows(Role::Reflect, Way::Empty));
        assert!(!follows(Role::Reflect, Way::Counted));
        assert!(follows(Role::History, Way::Direct));
        assert!(follows(Role::History, Way::Indirect));
        assert!(follows(Role::History, Way::Counted));
        assert!(!follows(Role::History, Way::Empty));
        assert_eq!(hold_places(Role::History), [HISTORY]);
        assert_eq!(hold_places(Role::Reflect), REFLECTIONS);
        assert!(hold_places(Role::Miss).is_empty());
    }

    /// A colour more than twice its grey is pulled towards it, its light
    /// kept; all the way at four times. One within twice is not.
    #[test]
    fn the_history_pulls_colours_far_from_grey() {
        let room = [0.5, 0.5, 0.5];
        // The sky's blue in a missed ray (its brightest channel over four
        // times its luma): grey, as bright.
        let sky = pack([0.1, 0.2, 1.0]);
        let was = unpack(sky);
        let c = unpack(history(sky, 0.5, room).expect("pulled"));
        assert!(close(c[0], c[2], 0.01) && close(c[1], c[2], 0.01), "{c:?}");
        assert!(close(luma(c), luma(was), 0.01), "{c:?} {was:?}");
        // Between twice and four times: part of the way.
        let red = unpack(pack([0.6, 0.06, 0.06]));
        let y = luma(red);
        let ratio = red[0] / y;
        assert!(ratio > 2.0 && ratio < 4.0, "{ratio}");
        let share = (ratio - 2.0) * 0.5;
        let c = unpack(history(pack(red), 100.0, room).expect("pulled"));
        assert!(close(c[0], red[0] + (y - red[0]) * share, 0.01), "{c:?}");
        assert!(close(luma(c), y, 0.01));
        // A lamp's warm light, within twice its grey, under the cap: left.
        assert_eq!(history(pack([1.0, 0.8, 0.6]), 2.0, room), None);
    }

    /// No brighter than `f` times the room's mean, hue kept; the mean
    /// counts as 0.05 at least.
    #[test]
    fn the_history_caps_at_the_rooms_mean() {
        let white = pack([10.0, 10.0, 10.0]);
        let c = unpack(history(white, 0.5, [0.2, 0.2, 0.2]).expect("held"));
        assert!(close(luma(c), 0.1, 0.01) && close(c[0], c[2], 0.01), "{c:?}");
        // A dark room (no mean): 0.05 of light at the least.
        let c = unpack(history(white, 0.5, [0.0; 3]).expect("held"));
        assert!(close(luma(c), 0.025, 0.01), "{c:?}");
        // A warm colour over the cap keeps its hue.
        let warm = pack([8.0, 6.0, 4.0]);
        let was = unpack(warm);
        let c = unpack(history(warm, 1.0, [0.1; 3]).expect("held"));
        assert!(close(luma(c), 0.1, 0.01));
        assert!(close(c[0] / c[2], was[0] / was[2], 0.02) && close(c[1] / c[2], was[1] / was[2], 0.02), "{c:?}");
        // Under the cap and near grey: left.
        assert_eq!(history(pack([0.05, 0.05, 0.05]), 0.5, [0.2; 3]), None);
    }

    #[test]
    fn packed_texels_come_back() {
        for c in [[0.0, 0.0, 0.0], [1.0, 0.5, 0.25], [12.0, 30.0, 0.01], [0.002, 0.003, 0.001]] {
            let back = unpack(pack(c));
            for (a, b) in c.iter().zip(back) {
                // Nine bits under the largest channel's exponent.
                assert!((a - b).abs() <= c[0].max(c[1]).max(c[2]) / 256.0, "{c:?} {back:?}");
            }
        }
        // 1.0 is 256 under exponent 16.
        assert_eq!(pack([1.0, 1.0, 1.0]), 256 | (256 << 9) | (256 << 18) | (16 << 27));
    }

    /// A texel brighter than `n` times the light around comes down to it, its
    /// hue kept; one under it is not written.
    #[test]
    fn the_hold_caps_and_keeps_the_hue() {
        let room = [0.05, 0.04, 0.03];
        let around = around([room; 4], [0.25; 4], room);
        assert!(close(luma(around), luma(room), 1e-5));
        // The sky's light on a floor indoors, blue-white.
        let sky = pack([20.0, 24.0, 30.0]);
        let written = held(sky, 1.0, around).expect("held");
        let c = unpack(written);
        assert!(close(luma(c), luma(around), 0.01), "{c:?}");
        let was = unpack(sky);
        for i in 0..3 {
            // The same shares of the channels' sum, within the packing.
            let share = |c: [f32; 3]| c[i] / (c[0] + c[1] + c[2]);
            assert!(close(share(c), share(was), 0.02), "{c:?} {was:?}");
        }
        // At twice the multiple, twice the light.
        let c2 = unpack(held(sky, 2.0, around).expect("held"));
        assert!(close(luma(c2), 2.0 * luma(around), 0.01));
        // A reflection darker than the room stays as it was.
        assert_eq!(held(pack([0.01, 0.01, 0.01]), 1.0, around), None);
        // No light around (the constant at 0 or a black room): black.
        assert_eq!(unpack(held(sky, 1.0, [0.0; 3]).expect("held")), [0.0; 3]);
    }

    /// The points are weighed bilinearly, then a fifth of the room's mean
    /// is mixed in.
    #[test]
    fn the_light_around_is_the_points_with_a_fifth_of_the_mean() {
        let points = [[1.0, 1.0, 1.0], [0.0; 3], [0.0; 3], [0.0; 3]];
        let a = around(points, [1.0, 0.0, 0.0, 0.0], [0.0; 3]);
        assert!(close(a[0], 0.8, 1e-6));
        let a = around([[0.0; 3]; 4], [0.25; 4], [1.0, 2.0, 3.0]);
        assert!(close(a[2], 0.6, 1e-6));
    }

    /// The rules tested here are the source's.
    #[test]
    fn the_passes_have_this_arithmetic() {
        let source = super::super::SOURCE;
        for line in [
            "return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);",
            "int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);",
            "around += b.x * b.y * float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);",
            "around = lerp(around, cells[CELLS].rgb, 0.2);",
            "float top = most * dot(around, LUMA);",
            "if (has > top) light[at.xy] = pack(c * (top / max(has, 1e-9)));",
            "float grey = saturate((peak / max(y, 1e-6) - 2.0) * 0.5);",
            "float cap = most * max(dot(cells[CELLS].rgb, LUMA), 0.05);",
            "if (grey <= 0.0 && y <= cap) return;",
            "c = lerp(c, y.xxx, grey);",
            "if (y > cap) c *= cap / y;",
        ] {
            assert!(source.contains(line), "{line}");
        }
    }
}
