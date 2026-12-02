//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'. That mean settles by the clock
//! (`VICTORY_AMBIENT_SETTLE`), and no point gets less than a floor of light
//! (`VICTORY_AMBIENT_FLOOR`), so that a room does not go black when its
//! lamps leave the screen.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Transparent surfaces and particles take their light from a volume the
//! title's rays fill: without them it holds the sky's light everywhere, and
//! the dust of a room shows as white specks. `VICTORY_AMBIENT_ALPHA` bounds
//! it as the air's ([`alpha`]).
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `VICTORY_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it. From trustno1-coder/VIctory-NVIDIA
//! 2db59d48 (the stand-in), 9f6fb779 (the alpha layer, on as upstream main
//! 829188e9 has it), 88e34a4c (without a depth, [`without_depth`]) and
//! a45bea7d (the depth made readable first), GPL-3.0-or-later; the search
//! of the tables for the image and the depth is upstream main's.
//!
//! The light still enters after the miss program, in the reflections'
//! temporal resolves and history: [`hold`] has passes after those, each off
//! unless its switch is set (`VICTORY_AMBIENT_REFLECT`, `VICTORY_REFLECT_MOST`).

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

mod hold;
mod seen;
pub(crate) use hold::{hold_follows, hold_places};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// Filters the light of transparent surfaces and particles, a volume
    /// before the eye (`CS_SpatialFilterAlpha`, the last program that writes
    /// it).
    Alpha,
    /// Resolves the traced reflections over time
    /// (`VICTORY_AMBIENT_REFLECT_IN` names the programs): after it each
    /// texel is held to a multiple of the light around ([`hold`]). Only
    /// while `VICTORY_AMBIENT_REFLECT` is set or `VICTORY_AB` names it.
    Reflect,
    /// Keeps the reflections' history (`CS_UpdateHistory`): after it each
    /// texel is held to a multiple of the room's mean, colours far from grey
    /// pulled towards it ([`hold`]). Only while `VICTORY_REFLECT_MOST` is set
    /// or `VICTORY_AB` names it.
    History,
}

impl Role {
    /// Whether a pass of ours holds the image this program wrote ([`hold`]),
    /// and so does not follow a dispatch that may have run no group.
    pub(crate) fn holds_image(self) -> bool {
        matches!(self, Role::Reflect | Role::History)
    }
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        // The holds of the reflections, last: no name given takes a program
        // of the roles above.
        hold::role(container)
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the filter writes the light of transparent surfaces (a volume of
/// R11G11B10; its direction goes to (1, 16)).
pub(crate) const ALPHA: (u8, u32) = (1, 24);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size). Variants bind them elsewhere: `draw.rs` searches.
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of
/// (then water's).
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// set, and the title's rays find nothing.
pub(crate) fn on() -> bool {
    (set() != Set::Off || specular().is_some()) && !crate::pipeline::builder_runs()
}

/// `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky (off in code, as upstream; `scripts/play-nvidia.ps1` sets 1).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// Whether the stand-in for reflections is set (`VICTORY_AMBIENT_SPECULAR`):
/// without it the miss program's tables are not searched.
pub(crate) fn reflections() -> bool {
    specular().is_some()
}

/// Whether the reflections of the alpha layer (glass, spectacles, foam and
/// wakes on water) take the stand-in too (`VICTORY_AMBIENT_SPECULAR_ALPHA`,
/// on unless `0`). Its pixels are of transparent surfaces and the depth read
/// is the opaque one behind them. Upstream 9f6fb779 made it opt-in for dark
/// patches on the water around a boat; upstream main 829188e9 has it on
/// again: those patches were water tiles the tile list had dropped
/// (`VICTORY_LOOPS_WAVE`), and without it glass in a dark room mirrors the
/// bright sky (its run fix2, spectacles 75 s into the opening).
pub(crate) fn specular_alpha() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("VICTORY_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "0"))
}

/// How far the hue of the title's own diffuse light may be from the
/// estimate's before it is dropped (`VICTORY_AMBIENT_HUE`, 0.15 unless set;
/// 0: kept whatever its hue). See the resolve's raise in [`SOURCE`]. From
/// cxchhh (its run lt9: teal, cyan and violet blocks
/// on diffuse surfaces, gone in lt11).
fn hue() -> f32 {
    static SET: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SET.get_or_init(|| {
        std::env::var("VICTORY_AMBIENT_HUE")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|v: &f32| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.15)
    })
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// The most light transparent surfaces and particles get from around them,
/// as a multiple of the light around (`VICTORY_AMBIENT_ALPHA=<multiple>`;
/// unset or 0: what the title has).
///
/// The title keeps that light in a volume before the eye (32x16 cells, 64
/// deep; a mean and a direction a cell) from rays of its own
/// (`CS_GatherAlphaVBuffer`, `CS_ShadeAlpha`, then a variance and a spatial
/// filter). Without the structures its rays find the sky from everywhere,
/// and the dust in a room's air is lit as under the open sky: white specks
/// all over the picture. Right after the spatial filter the volume is
/// bounded by the pass that bounds the air's light ([`air`]). From
/// KyleS98/VIctory-Neo a6e85c6 (Kyle Soderlund, GPL-3.0): flipped on and off
/// in one view in the first house of the story (RTX 3090 Ti), the specks are
/// there without the bound and gone with it, at 1 and at 4; on the deck
/// outside nothing seen changes. Another fork sets 4 in
/// its launcher (inside the house: no specks and nothing else changed; on
/// the balcony the same either way).
fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_ALPHA").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// LOCAL: how many times the estimate the title's own result may keep
/// (`VICTORY_AMBIENT_MOST=<multiple>`, 4 when unset). Without rays the
/// probes hold the sky's light indoors too; at 4 times the estimate a room
/// looked towards a window or the sky goes very bright.
fn most() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_MOST").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(4.0)
    })
}

/// `VICTORY_AMBIENT_TYPICAL_BOUND=1` (off unless set; with `VICTORY_AB`
/// naming it, in diagnostics builds, on and off while the title runs): the
/// light the title's own resolve left is bounded at `VICTORY_AMBIENT_MOST`
/// times the estimate or times the title's own typical light this frame,
/// whichever is more ([`SOURCE`]'s `typical` and its raise).
///
/// The estimate is made of what the screen shows. Out of doors, looking down
/// at dark asphalt, it falls to a fraction of the sky's light, which the
/// title's probes hold whichever way the camera looks, and bounding their
/// light by a multiple of it darkens the whole world for that frame (a
/// one-frame "light bulb flicker" was seen in play). The title's typical
/// light is the median of what its resolve left on the surfaces seen (the
/// sky and the two kinds of garbage the raise drops left out), at four places
/// around each of the 160x90 points: about 0 indoors, where it leaves black,
/// so nothing changes there; the sky's light out of doors.
///
/// From ReTerryDavis/ReVIctory 8236863be1 (zeex64), GPL-3.0-or-later: its
/// bound alone. Left out of it: the raise by the share of the estimate the
/// typical light does not give, and the typical light in the bounds of the
/// reflections and the air (passes of its own this code does not have).
/// There the tally sums into a byte buffer with atomics; here one group of
/// 1024 threads tallies in shared memory and keeps the median after the
/// cells ([`TYPICAL_BYTES`]).
fn typical_bound() -> bool {
    crate::asked!("VICTORY_AMBIENT_TYPICAL_BOUND")
}

/// `VICTORY_AMBIENT_INDOOR_BOUND=1` (off unless set; with `VICTORY_AB`
/// naming it, in diagnostics builds, on and off while the title runs): the
/// light the title's own resolve left is kept above the estimate only as far
/// as its typical light this frame ([`typical_bound`]'s median) reaches the
/// estimate. The multiple is `1 + (bound - 1) * min(typical / estimate, 1)`
/// with `bound` as before (`VICTORY_AMBIENT_MOST`, by the fresh seconds):
/// out of doors, where the title's probes hold the sky's light on most
/// surfaces, it is `bound`, as before; indoors, where its resolve leaves most
/// surfaces black and the typical light is about 0, it is 1.
///
/// Why: in a dark room the title's resolve still leaves the sky's light on a
/// few surfaces (the player's session of 1 Dec, frame 36240 at 20:26:49: the
/// pale shelves and the white bins of a shed at the picture's left and right
/// edges, lit blue-white as under the open sky, the rest of the room dark;
/// frame 41884, a pale wall at the left edge of a dark room). The raise
/// keeps that light up to `most` (2) times the estimate while the surfaces
/// the title left black get the estimate's share (0.8): up to two and a half
/// times as bright, in the sky's hue (the raise's hue test keeps it wherever
/// the estimate's hue is near enough the sky's). With this switch those
/// surfaces are held to the estimate. Not seen yet: whether that is enough
/// (the switch's A/B in front of such a surface tells).
///
/// With [`typical_bound`] also on, its bound applies as well (the larger
/// of the two). Its passes are made when either switch may run.
fn indoor_bound() -> bool {
    crate::asked!("VICTORY_AMBIENT_INDOOR_BOUND")
}

/// Whether [`typical_bound`]'s passes are made: its switch or
/// [`indoor_bound`]'s set, or named by `VICTORY_AB`. Not made otherwise, and
/// the raise is the one before.
fn typical_made() -> bool {
    static MADE: OnceLock<bool> = OnceLock::new();
    *MADE.get_or_init(|| {
        let typical = crate::switch::on("VICTORY_AMBIENT_TYPICAL_BOUND")
            || hold::ab_bit("VICTORY_AMBIENT_TYPICAL_BOUND").is_some();
        if typical {
            tracing::info!(
                "the title's own diffuse light bounded by the estimate or by its own typical light, whichever is \
                 more (VICTORY_AMBIENT_TYPICAL_BOUND)"
            );
        }
        typical || indoor_made()
    })
}

/// Whether [`indoor_bound`]'s raises are made: its switch set, or named by
/// `VICTORY_AB`.
fn indoor_made() -> bool {
    static MADE: OnceLock<bool> = OnceLock::new();
    *MADE.get_or_init(|| {
        let made = crate::switch::on("VICTORY_AMBIENT_INDOOR_BOUND")
            || hold::ab_bit("VICTORY_AMBIENT_INDOOR_BOUND").is_some();
        if made {
            tracing::info!(
                "the title's own diffuse light above the estimate only as far as its typical light reaches the \
                 estimate (VICTORY_AMBIENT_INDOOR_BOUND)"
            );
        }
        made
    })
}

/// The least bounced light the estimate puts anywhere, as the constant
/// stand-in's level (`VICTORY_AMBIENT_FLOOR=<level>`; 0.1 when unset, 0:
/// none). The estimate is made of what is on screen: without a floor a room
/// went black once its lamps left the screen (ViceTux 4e724959, its prison
/// without rays; off in its code, 0.1 in that commit's Linux launcher, taken
/// here; the part-2 research named 0.35, which risks washing dark rooms out:
/// judge by eye before raising it).
fn floor() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| parse_floor(std::env::var("VICTORY_AMBIENT_FLOOR").ok().as_deref()))
}

fn parse_floor(set: Option<&str>) -> f32 {
    match set.map(str::trim) {
        None | Some("") => 0.1,
        Some(set) => set.parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0),
    }
}

/// How the slow mean of the light around follows the frames
/// (`VICTORY_AMBIENT_SETTLE=<time constant in ms>[,<jump factor>[,<fresh
/// seconds>]]`; `4000,0` when unset; 0: 0.04 of the way a frame, as before,
/// which is 25 frames: 0.8 s at the console's 30 frames a second, 2-4 s at
/// 7-13). Set, it is the same share of the way a second whatever the frame
/// rate, and a change by more than the jump factor (3 if not given; 0: none)
/// is taken at once. Fresh seconds (0 if not given: none): for that long
/// after such a jump the light the title's own resolve left is bounded by
/// the estimate, not `VICTORY_AMBIENT_MOST` times it, rising back by the end.
/// From TaynanGT (its settle(); the light probe and the
/// rest of that commit are not taken), `4000,0` as its Linux launcher sets.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Settle {
    ms: f32,
    jump: f32,
    fresh: f32,
}

fn parse_settle(set: Option<&str>) -> Option<Settle> {
    let set = match set.map(str::trim) {
        None | Some("") => "4000,0",
        Some(set) => set,
    };
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
    let ms = parts.next().flatten().filter(|v| v.is_finite() && *v > 0.0)?;
    let jump = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(3.0);
    let fresh = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);
    Some(Settle { ms, jump, fresh })
}

fn settle() -> Option<Settle> {
    static SET: OnceLock<Option<Settle>> = OnceLock::new();
    *SET.get_or_init(|| {
        let settle = parse_settle(std::env::var("VICTORY_AMBIENT_SETTLE").ok().as_deref());
        if let Some(Settle { ms, jump, fresh }) = settle {
            tracing::info!(
                ms,
                jump,
                fresh,
                "the stand-in's mean of the light around settles by the clock (VICTORY_AMBIENT_SETTLE)"
            );
        }
        settle
    })
}

/// The share of the way the slow mean goes at a keeping `dt` milliseconds
/// after the last ([`Role::Radiance`]; the other passes do not read it).
fn follow(settle: Option<Settle>, role: Role, dt: f32) -> f32 {
    match settle {
        Some(settle) if role == Role::Radiance => 1.0 - (-dt / settle.ms).exp(),
        _ => 0.04,
    }
}

/// Milliseconds since the last keeping ([`Role::Radiance`], once a frame);
/// the first, and after a pause of over a second, as a frame of 30. Other
/// roles: the last answer.
fn frame_ms(role: Role) -> f32 {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    static DT: AtomicU32 = AtomicU32::new(0x4204_0000); // 33.0
    if role != Role::Radiance {
        return f32::from_bits(DT.load(Relaxed));
    }
    let now = crate::host::now_ms();
    let last = LAST.swap(now, Relaxed);
    let dt = match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    };
    DT.store(dt.to_bits(), Relaxed);
    dt
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float hue;
    float jump; float fresh; float dt; float floor_level;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are.
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    // (`jump` > 0: a change of more than that factor either way is
    // followed at once, as a new room is; TaynanGT.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    bool jumped = jump > 0.0 && max(a / b, b / a) > jump;
    // Its fourth part: seconds since the light around last jumped (from
    // 0.001; 0: nothing kept yet).
    float age = was.a > 0.0 && !jumped ? was.a + dt : 0.001;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, jumped ? 1.0 : follow) : now, age);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    // LOCAL: a NaN or infinity in the air is summed along every view ray
    // through it: black or white patches floating in the room.
    if (any(isnan(c)) || any(isinf(c))) { scattered[at] = 0; return; }
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
#ifdef SEEN
    // (VICTORY_REFLECT_SEEN, `seen.rs`) The direction's share taken on the
    // light's grey, so the hue is the points' own, and only for a ray that
    // goes on away from the eye's side, towards what the screen shows: one
    // back towards the eye (glass, a mirror or an eye facing the camera)
    // takes the light around as it is.
    float lean = dot(float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum, LUMA);
    float ahead = saturate(1.0 + 2.0 * ray.z);
    float3 found = all * clamp(1.0 + 2.0 * ahead * lean / max(dot(all, LUMA), 1e-6), 0.1, 3.0);
#else
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
#endif
    found = lerp(found, cells[CELLS].rgb, 0.2) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef BOUND
RWTexture2D<float3> reflected : register(u0);
// The same image where the scene's depth was not among the program's tables
// (no point, no normal, so no reflected direction): each texel takes the
// light the points around the surface seen there hold, whatever its
// direction, and the room's slow mean before any point was gathered
// (`strength`: 1 once they were). `level` and `constant` as above.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 found = cells[CELLS].rgb;
    if (strength > 0.0) {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        found = lerp(seen_there, found, 0.2);
    }
    found *= level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#if defined(RAISE) || defined(HOLD) || defined(HISTORY) || defined(TYPICAL)
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
#endif

#ifdef HOLD
// The reflections a temporal resolve wrote (`hold`, VICTORY_AMBIENT_REFLECT):
// no brighter than `most` times the light around, as the estimate has it at
// the four points about the texel with a fifth of the room's slow mean, or
// the constant; hue kept. Texels under it are not written. (Ahyildiz's
// trustno1-coder/VIctory-NVIDIA #818, from TaynanGT, from
// avatarmanz/VIctory-7900XTX #314; beloooo's idea, VIctory-Belobug-AMD
// 44dcd437.)
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    light.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 around = float3(1.0, 0.98, 0.94) * constant;
    if (constant <= 0.0) {
        float2 g = (float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY) - 0.5;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        around = 0;
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
            float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
            uint at0 = (q.y * PX + q.x) * 3;
            around += b.x * b.y * float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        }
        around = lerp(around, cells[CELLS].rgb, 0.2);
    }
    float top = most * dot(around, LUMA);
    float3 c = unpack(light[at.xy]);
    float has = dot(c, LUMA);
    if (has > top) light[at.xy] = pack(c * (top / max(has, 1e-9)));
}
#endif

#ifdef HISTORY
// The reflections' history `CS_UpdateHistory` keeps (`hold`,
// VICTORY_REFLECT_MOST): a colour whose brightest channel is more than twice
// its grey (its luma) pulled towards that grey, all the way at four times
// (nothing the scene lights does that; the sky of a missed ray or a stale
// history does), then no brighter than `most` times the room's slow mean (at
// least 0.05 of it); hue otherwise kept. Texels it leaves as they were are
// not written. (NotRexed's another fork.)
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void history(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    light.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 c = unpack(light[at.xy]);
    float y = dot(c, LUMA);
    float peak = max(c.r, max(c.g, c.b));
    float grey = saturate((peak / max(y, 1e-6) - 2.0) * 0.5);
    float cap = most * max(dot(cells[CELLS].rgb, LUMA), 0.05);
    if (grey <= 0.0 && y <= cap) return;
    c = lerp(c, y.xxx, grey);
    if (y > cap) c *= cap / y;
    light[at.xy] = pack(c);
}
#endif

#ifdef TYPICAL
// The title's own typical light this frame (VICTORY_AMBIENT_TYPICAL_BOUND;
// zeex64's, ReTerryDavis/ReVIctory 8236863be1): the median of what its
// resolve left at four places around each of the 160x90 points (not the sky,
// not the two kinds of garbage the raise drops), by octaves of brightness,
// at TYPICAL_AT (x; y: how many places were tallied). About 0 indoors, where
// it leaves black; the sky's light out of doors, whichever way the camera
// looks. One group: the bins in its shared memory.
#define TYPICAL_AT (2 * CELLS + 1)
#define BINS 32
groupshared uint bins[BINS];
[RootSignature(RS)]
[numthreads(32, 32, 1)]
void typical(uint index : SV_GroupIndex) {
    if (index < BINS) bins[index] = 0;
    GroupMemoryBarrierWithGroupSync();
    float2 size = float2(width, height);
    float2 cell = size / float2(PX, PY);
    [loop]
    for (uint n = index; n < PX * PY * 4; n += 1024) {
        uint q = n >> 2;
        uint k = n & 3;
        int2 p = int2((float2(q % PX, q / PX) + float2(k & 1, k >> 1) * 0.5 + 0.25) * cell);
        if (seen(p, size).z > 900.0) continue;
        float3 c = unpack(light[p]);
        if (c.g < 0.5 * min(c.r, c.b) && max(c.r, c.b) > 0.02) continue;
        if (c.b > 2.5 * c.g && c.b > c.r && c.b > 0.02) continue;
        float l = dot(c, LUMA);
        uint bin = l < exp2(-16.0) ? 0 : uint(clamp(floor(log2(l)) + 17.0, 1.0, BINS - 1.0));
        InterlockedAdd(bins[bin], 1);
    }
    GroupMemoryBarrierWithGroupSync();
    if (index != 0) return;
    uint count = 0;
    for (uint i = 0; i < BINS; i++) count += bins[i];
    // (Fewer than 64 places: the view is sky, or nothing is known.)
    float middle = float(count) * 0.5, before = 0.0, t = 0.0;
    if (count >= 64) {
        for (uint j = 0; j < BINS; j++) {
            float m = float(bins[j]);
            if (before + m >= middle) {
                // Within the octave by the share below the middle; the
                // lowest octave is black.
                t = j == 0 ? 0.0 : exp2(float(j) - 17.0 + saturate((middle - before) / max(m, 1.0)));
                break;
            }
            before += m;
        }
    }
    cells[TYPICAL_AT] = float4(t, float(count), 0.0, 0.0);
}
#endif

#if defined(RAISE) || defined(TYPICAL)
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    // The least light a point gets (`VICTORY_AMBIENT_FLOOR`, ViceTux
    // 4e724959): the estimate cannot see lamps off the screen, and a room
    // went black when they left it.
    found = max(found, float3(1.0, 0.98, 0.94) * floor_level * open);
    float3 was = unpack(light[p]);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped, as VIctory-Belobug-AMD does ("Filter magenta garbage
    // probes"). Seen on an RTX 5080 as a purple-blue glow on a lit sheet of
    // paper in the prison cell (trustno1-coder/VIctory-NVIDIA 826ba150).
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    // Any other hue of it (teal, cyan, green, in blocks low on posts and
    // hulls by the water, slowly changing): the title's value is kept only
    // with the hue of the estimate, which is the light this frame shows.
    // Without the structure builder what it resolves is the sky's light or
    // other memory, and the estimate holds the sky's light too
    // (`VICTORY_AMBIENT_HUE`: the largest difference of the two hues, as
    // shares of the sum of the channels; 0: not looked at; cxchhh).
    if (hue > 0.0) {
        float ws = was.r + was.g + was.b;
        float fs = found.r + found.g + found.b;
        if (ws > 0.02 && fs > 1e-4) {
            float3 dd = abs(was / ws - found / fs);
            if (max(dd.r, max(dd.g, dd.b)) > hue) was = 0.0;
        }
    }
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory. For `fresh` seconds after
    // the light around jumped (a new room) it counts for no more than the
    // estimate, then up to `most` times it again: its history holds the
    // place before (TaynanGT; 0: always `most`).
    float bound = fresh > 0.0 ? lerp(1.0, most, saturate(cells[CELLS].a / fresh)) : most;
    float top = max(dot(found, LUMA) * bound, 1e-6);
#ifdef TYPICAL
    // Nor below `most` times the title's own typical light (`typical`): a
    // frame whose estimate dips (dark asphalt below the camera, while the
    // title's probes still hold the sky's light) does not darken the world
    // for that frame. Indoors it is about 0: as before. For `fresh` seconds
    // after a jump of the light around it counts from nothing up, as its
    // history holds the place before.
    float ramp = fresh > 0.0 ? saturate(cells[CELLS].a / fresh) : 1.0;
#ifdef INDOOR
    // (`VICTORY_AMBIENT_INDOOR_BOUND`.) Above the estimate only as far as
    // the title's typical light reaches it: where its resolve leaves most
    // surfaces black (indoors, typical about 0) the few it leaves the sky's
    // light on are no brighter than the estimate, not `most` times it (pale
    // shelves and bins lit as under the open sky in a dark shed); out of
    // doors (typical at the estimate or above) `bound` as before.
    float e = max(dot(found, LUMA), 1e-6);
    top = max(e * lerp(1.0, bound, saturate(cells[TYPICAL_AT].x * ramp / e)), 1e-6);
#endif
#ifndef INDOOR_ALONE
    top = max(top, cells[TYPICAL_AT].x * ramp * most);
#endif
#endif
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    light[p] = pack(max(was, found));
}
#endif
"#;

/// The passes' root constants (the `Set` cbuffer of [`SOURCE`]).
const WORDS: usize = 16;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1) * 16;
/// After them, with [`typical_bound`]'s passes: the title's typical light
/// (`TYPICAL_AT` in [`SOURCE`]).
const TYPICAL_BYTES: u64 = 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

/// The defines of [`indoor_bound`]'s raises in [`SOURCE`]: with
/// [`typical_bound`]'s bound, and alone.
const INDOOR: &str = "TYPICAL\n#define INDOOR";
const INDOOR_ALONE: &str = "TYPICAL\n#define INDOOR\n#define INDOOR_ALONE";

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// `reflect` keeping the hue of the light around ([`seen`]): made only
    /// while it may run (`VICTORY_REFLECT_SEEN` set or named by
    /// `VICTORY_AB`); `None` too if it did not compile.
    reflect_seen: Option<ID3D12PipelineState>,
    /// `None`: it did not compile (the others stand all the same).
    bound: Option<ID3D12PipelineState>,
    /// The hold of the reflections' resolves ([`hold`]): made only while it
    /// may run (`VICTORY_AMBIENT_REFLECT` set or named by `VICTORY_AB`);
    /// `None` too if it did not compile.
    hold: Option<ID3D12PipelineState>,
    /// The hold of the reflections' history, as `hold` (`VICTORY_REFLECT_MOST`).
    history: Option<ID3D12PipelineState>,
    /// The title's typical light and the raises that bound by it
    /// ([`typical_bound`], [`indoor_bound`]): made only while either may run.
    typical: Option<Typical>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The title's typical light and the raises that bound by it.
struct Typical {
    typical: ID3D12PipelineState,
    /// [`typical_bound`]'s raise.
    raise: ID3D12PipelineState,
    /// [`indoor_bound`]'s raise alone, and with [`typical_bound`]'s: made
    /// only while it may run; `None` too if they did not compile.
    indoor: Option<(ID3D12PipelineState, ID3D12PipelineState)>,
}

impl Typical {
    /// The raise for the switches as they are now, or `None` for the one
    /// before (neither on, or the indoor raises not made).
    fn raise(&self, typical: bool, indoor: bool) -> Option<&ID3D12PipelineState> {
        let indoor = if indoor { self.indoor.as_ref() } else { None };
        match (indoor, typical) {
            (Some((alone, _)), false) => Some(alone),
            (Some((_, both)), true) => Some(both),
            (None, true) => Some(&self.raise),
            (None, false) => None,
        }
    }
}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let reflect_seen = if seen::made() {
        pipeline("REFLECT\n#define SEEN", s!("reflect_light"))
            .inspect_err(|e| {
                tracing::warn!(error = %e, "no stand-in for reflections that keeps the hue (VICTORY_REFLECT_SEEN)")
            })
            .ok()
    } else {
        None
    };
    let bound = pipeline("BOUND", s!("bound_light"))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for reflections without the scene's depth"))
        .ok();
    // Not made unless it may run, and on its own: without it the rest of the
    // stand-in still runs.
    let hold = if hold::reflect_made() {
        pipeline("HOLD", s!("hold")).inspect_err(|e| tracing::warn!(error = %e, "no hold of the reflections")).ok()
    } else {
        None
    };
    let history = if hold::history_made() {
        pipeline("HISTORY", s!("history"))
            .inspect_err(|e| tracing::warn!(error = %e, "no hold of the reflections' history"))
            .ok()
    } else {
        None
    };
    let typical = if typical_made() {
        match (pipeline("TYPICAL", s!("typical")), pipeline("TYPICAL", s!("raise"))) {
            (Ok(typical), Ok(raise)) => {
                let indoor = if indoor_made() {
                    match (pipeline(INDOOR_ALONE, s!("raise")), pipeline(INDOOR, s!("raise"))) {
                        (Ok(alone), Ok(both)) => Some((alone, both)),
                        (Err(e), _) | (_, Err(e)) => {
                            tracing::warn!(error = %e, "no bound of the title's light indoors by the estimate");
                            None
                        }
                    }
                } else {
                    None
                };
                Some(Typical { typical, raise, indoor })
            }
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(error = %e, "no bound by the title's typical light");
                None
            }
        }
    } else {
        None
    };
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        reflect_seen,
        bound,
        hold,
        history,
        // (Room for the typical light only where it is kept.)
        cells: made(CELL_BYTES + if typical.is_some() { TYPICAL_BYTES } else { 0 })?,
        typical,
        points: made(POINT_BYTES)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the points have been gathered once (by either stand-in): what
/// [`without_depth`] may read of them.
static GATHERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_AMBIENT_SPECULAR_BOUND=1` (off by default, as upstream 88e34a4c):
/// a dispatch of the miss program whose tables hold the rays' image and no
/// depth of the picture is followed all the same, by [`without_depth`].
///
/// Why (upstream's notes): in the title's first minutes (the office of the
/// opening) the place of the depth held a 1x1 texture and no table entry was
/// a depth of twice the image's size, so the stand-in ran in no frame for
/// about three minutes: 241 to 570 dispatches every ten seconds left with
/// the sky's light, in a room a hundred times darker. Skin, glasses and eyes
/// mirrored the sky. (Upstream main's search of the frame's table, in
/// `draw.rs`, finds that depth in most of those frames now.)
fn bound_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_SPECULAR_BOUND").is_some_and(|v| v == "1"))
}

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`] and [`Role::Miss`].
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    /// Those followed without a depth ([`without_depth`]).
    bound: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    bound: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
    /// Followed without a depth ([`without_depth`]).
    Bound,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::Bound => {
            s.bound.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them; {} without a depth among their tables \
         given the light around instead, whatever its direction (VICTORY_AMBIENT_SPECULAR_BOUND=1: now {})",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.bound.swap(0, Relaxed),
        if bound_asked() { "on" } else { "off" },
    );
}

/// After a dispatch of the miss program whose tables hold the rays' image
/// (`views.image`) and no depth of the picture, in `list` with the program's
/// view heap set ([`bound_asked`]). No point and no normal can be had, so no
/// reflected direction: every texel takes the light the points gathered
/// around the surface seen there (last frame's, by its place on screen), and
/// the room's slow mean before any were gathered. The screen-space resolve
/// that comes next still writes what it found over it, as after [`after`].
/// Replaces the list's compute root signature and pipeline; false if it
/// recorded nothing (the switch is off, or no frame's light was kept yet).
pub(crate) fn without_depth(list: &HostList, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(Specular { share, sky }) = specular() else {
        return false;
    };
    if !bound_asked() || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(bound) = &pass.bound else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            share,
            sky,
            "a stand-in for reflections without the scene's depth (VICTORY_AMBIENT_SPECULAR_BOUND=1)"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let gathered = if GATHERED.load(Ordering::Relaxed) { 1.0f32 } else { 0.0 };
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip([share, sky, gathered]) {
        *to = v.to_bits();
    }
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the pass reads no depth (no table is given for
    // it, as for the keep); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(bound);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
    true
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    // The holds of the reflections have passes of their own.
    if role.holds_image() {
        return hold::after(list, role, views);
    }
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Alpha && (constant > 0.0 || alpha() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    let dt = frame_ms(role);
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = follow(settle(), role, dt).to_bits();
    words[9] = most().to_bits();
    // (The air's pass bounds the transparent surfaces' volume too, by its
    // own multiple.)
    words[10] = if role == Role::Alpha { alpha() } else { air() }.to_bits();
    words[11] = hue().to_bits();
    words[12] = settle().map_or(0.0, |s| s.jump).to_bits();
    words[13] = settle().map_or(0.0, |s| s.fresh).to_bits();
    words[14] = (dt / 1000.0).to_bits();
    words[15] = floor().to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        if let Some(depth) = views.depth {
            l.SetComputeRootDescriptorTable(1, depth);
        }
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air | Role::Alpha => {
                run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2))
            }
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                }
                // The title's typical light first, from what its resolve
                // left, then the raise that bounds by it too
                // (`VICTORY_AMBIENT_TYPICAL_BOUND`, `VICTORY_AMBIENT_INDOOR_BOUND`);
                // else the raise as before.
                let bounded = match &pass.typical {
                    Some(t) if constant == 0.0 => {
                        t.raise(typical_bound(), indoor_bound()).map(|raise| (&t.typical, raise))
                    }
                    _ => None,
                };
                let raise = match bounded {
                    Some((typical, raise)) => {
                        run(typical, 1, 1, 1);
                        raise
                    }
                    None => &pass.raise,
                };
                run(raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
                GATHERED.store(true, Ordering::Relaxed);
                let reflect = match &pass.reflect_seen {
                    Some(seen) if seen::on() => seen,
                    _ => &pass.reflect,
                };
                run(reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            // (`hold::after`, above.)
            Role::Reflect | Role::History => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn floor_settings() {
        assert_eq!(parse_floor(None), 0.1);
        assert_eq!(parse_floor(Some(" ")), 0.1);
        assert_eq!(parse_floor(Some("0")), 0.0);
        assert_eq!(parse_floor(Some("off")), 0.0);
        assert_eq!(parse_floor(Some("-1")), 0.0);
        assert_eq!(parse_floor(Some("0.1")), 0.1);
    }

    #[test]
    fn settle_settings() {
        let on = Some(Settle { ms: 4000.0, jump: 0.0, fresh: 0.0 });
        assert_eq!(parse_settle(None), on);
        assert_eq!(parse_settle(Some("")), on);
        assert_eq!(parse_settle(Some("4000,0")), on);
        assert_eq!(parse_settle(Some("0")), None);
        assert_eq!(parse_settle(Some("off")), None);
        assert_eq!(parse_settle(Some("2000")), Some(Settle { ms: 2000.0, jump: 3.0, fresh: 0.0 }));
        assert_eq!(parse_settle(Some("2000, 4, 1.5")), Some(Settle { ms: 2000.0, jump: 4.0, fresh: 1.5 }));
    }

    /// By the clock the mean goes the same share of the way a second at any
    /// frame rate; without it 0.04 a frame.
    #[test]
    fn the_mean_follows_by_the_clock() {
        let settle = parse_settle(None);
        let second = |dt: f32| {
            let frames = (1000.0 / dt).round() as i32;
            1.0 - (1.0 - follow(settle, Role::Radiance, dt)).powi(frames)
        };
        assert!((second(50.0) - second(100.0)).abs() < 1e-4);
        assert!((second(50.0) - (1.0 - (-0.25f32).exp())).abs() < 1e-4);
        assert_eq!(follow(None, Role::Radiance, 50.0), 0.04);
        assert_eq!(follow(settle, Role::Resolve, 50.0), 0.04);
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    /// The raise's bound with `VICTORY_AMBIENT_TYPICAL_BOUND`, as the source
    /// has it: `most` times the estimate (by the fresh seconds' `bound`) or
    /// times the title's typical light (by their `ramp`), whichever is more.
    fn typical_top(estimate: f32, bound: f32, most: f32, typical: f32, ramp: f32) -> f32 {
        (estimate * bound).max(1e-6).max(typical * ramp * most)
    }

    /// The octave a light is tallied in, as the source's `typical`.
    fn typical_bin(l: f32) -> usize {
        if l < 2f32.powi(-16) { 0 } else { (l.log2().floor() + 17.0).clamp(1.0, 31.0) as usize }
    }

    /// The median of the tally, as the source's `typical`.
    fn typical_of(bins: &[u32; 32]) -> f32 {
        let count: u32 = bins.iter().sum();
        if count < 64 {
            return 0.0;
        }
        let middle = count as f32 * 0.5;
        let mut before = 0.0;
        for (j, &n) in bins.iter().enumerate() {
            let m = n as f32;
            if before + m >= middle {
                if j == 0 {
                    return 0.0;
                }
                return 2f32.powf(j as f32 - 17.0 + ((middle - before) / m.max(1.0)).clamp(0.0, 1.0));
            }
            before += m;
        }
        0.0
    }

    fn tally(lights: &[(f32, u32)]) -> [u32; 32] {
        let mut bins = [0u32; 32];
        for &(l, n) in lights {
            bins[typical_bin(l)] += n;
        }
        bins
    }

    /// The bound is `most` times the estimate or the title's typical light,
    /// whichever is more: indoors (typical 0) as before; out of doors a dip
    /// of the estimate does not take the title's light down.
    #[test]
    fn the_typical_bound_takes_the_larger() {
        // Indoors: as before, whatever the estimate.
        assert_eq!(typical_top(0.3, 2.0, 2.0, 0.0, 1.0), 0.6);
        assert_eq!(typical_top(0.0, 2.0, 2.0, 0.0, 1.0), 1e-6);
        // Dark asphalt below the camera, the sky's light in the probes.
        let top = typical_top(0.02, 2.0, 2.0, 0.8, 1.0);
        assert_eq!(top, 1.6);
        // The title's light at the sky's level is kept whole, not cut to
        // 0.04 (a twentieth of it).
        let has = 1.2f32;
        assert_eq!((top / has).min(1.0), 1.0);
        // A bright estimate is the bound, as before.
        assert_eq!(typical_top(2.0, 2.0, 2.0, 0.5, 1.0), 4.0);
        // Fresh after a jump: the typical light counts from nothing up.
        assert_eq!(typical_top(0.02, 1.0, 2.0, 0.8, 0.0), 0.02);
        assert_eq!(typical_top(0.02, 1.0, 2.0, 0.8, 0.5), 0.8);
    }

    /// The typical light is the median of the tally, within its octave; 0
    /// where most of the surfaces seen are black (indoors) or too few were
    /// tallied.
    #[test]
    fn the_typical_light_is_the_median() {
        assert_eq!(typical_bin(0.0), 0);
        assert_eq!(typical_bin(1e-6), 0);
        assert_eq!(typical_bin(1.0), 17);
        assert_eq!(typical_bin(3.0), 18);
        assert_eq!(typical_bin(1e9), 31);
        // All at 1: in [1, 2).
        let t = typical_of(&tally(&[(1.0, 100)]));
        assert!((1.0..2.0).contains(&t), "{t}");
        // Out of doors, a third of it black asphalt: in the sky's octave.
        let t = typical_of(&tally(&[(0.0, 30), (3.0, 70)]));
        assert!((2.0..4.0).contains(&t), "{t}");
        // Indoors: most of it black.
        assert_eq!(typical_of(&tally(&[(0.0, 70), (3.0, 30)])), 0.0);
        // Too few places.
        assert_eq!(typical_of(&tally(&[(3.0, 63)])), 0.0);
    }

    /// The raise's bound with `VICTORY_AMBIENT_INDOOR_BOUND` alone, as the
    /// source has it: the estimate times a multiple that goes from 1 (the
    /// title's typical light 0) to `bound` (typical at the estimate or above).
    fn indoor_top(estimate: f32, bound: f32, typical: f32, ramp: f32) -> f32 {
        let e = estimate.max(1e-6);
        let reach = (typical * ramp / e).clamp(0.0, 1.0);
        (e * (1.0 + (bound - 1.0) * reach)).max(1e-6)
    }

    /// Indoors (typical 0) the title's light is held to the estimate, not
    /// `most` times it; out of doors the bound is as before; between, in
    /// proportion; with the typical bound too, the larger of the two.
    #[test]
    fn the_indoor_bound_holds_to_the_estimate_indoors() {
        // The shed: the estimate 0.3, the title black on most surfaces.
        assert_eq!(indoor_top(0.3, 2.0, 0.0, 1.0), 0.3);
        // A shelf the title left the sky's light on (1.5): held to 0.3, not
        // 0.6 as without the switch.
        let has = 1.5f32;
        let held = has * (indoor_top(0.3, 2.0, 0.0, 1.0) / has).min(1.0);
        assert!((held - 0.3).abs() < 1e-6, "{held}");
        assert_eq!(typical_top(0.3, 2.0, 2.0, 0.0, 1.0), 0.6);
        // Out of doors: the typical light at or above the estimate, as before.
        assert_eq!(indoor_top(0.5, 2.0, 0.5, 1.0), 1.0);
        assert_eq!(indoor_top(0.5, 2.0, 3.0, 1.0), 1.0);
        // Half way.
        let half = indoor_top(0.4, 2.0, 0.2, 1.0);
        assert!((half - 0.6).abs() < 1e-6, "{half}");
        // Fresh after a jump: the typical light counts from nothing up, and
        // the fresh bound is 1 anyway.
        assert_eq!(indoor_top(0.4, 1.0, 0.8, 0.0), 0.4);
        // No estimate: nothing kept.
        assert_eq!(indoor_top(0.0, 2.0, 0.0, 1.0), 1e-6);
        // With the typical bound: dark asphalt below the camera out of doors
        // keeps the sky's light, as that bound alone does.
        let both = indoor_top(0.02, 2.0, 0.8, 1.0).max(0.8 * 2.0);
        assert_eq!(both, typical_top(0.02, 2.0, 2.0, 0.8, 1.0));
    }

    /// The rules tested above are the source's.
    #[test]
    fn the_typical_bound_is_the_sources() {
        for line in [
            "float ramp = fresh > 0.0 ? saturate(cells[CELLS].a / fresh) : 1.0;",
            "top = max(top, cells[TYPICAL_AT].x * ramp * most);",
            "float e = max(dot(found, LUMA), 1e-6);",
            "top = max(e * lerp(1.0, bound, saturate(cells[TYPICAL_AT].x * ramp / e)), 1e-6);",
            "#ifndef INDOOR_ALONE",
            "uint bin = l < exp2(-16.0) ? 0 : uint(clamp(floor(log2(l)) + 17.0, 1.0, BINS - 1.0));",
            "t = j == 0 ? 0.0 : exp2(float(j) - 17.0 + saturate((middle - before) / max(m, 1.0)));",
            "if (count >= 64) {",
            "#define TYPICAL_AT (2 * CELLS + 1)",
        ] {
            assert!(SOURCE.contains(line), "{line}");
        }
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"..indirect_light_probes:CS_SpatialFilterAlpha_08e7839f_Wrapped.."), Some(Role::Alpha));
        assert_eq!(role(b"..CS_VarianceFilterAlpha_b92710bc_Wrapped.."), None);
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(role(b"..CS_RayMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped.."), None);
    }

    /// Every pass compiles: one that did not would take the stand-in away
    /// at the first frame (and the one without a depth, itself alone).
    /// (Upstream main 829188e9's test.)
    #[test]
    fn the_passes_compile() {
        let passes = [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("BOUND", s!("bound_light")),
            ("HOLD", s!("hold")),
            ("HISTORY", s!("history")),
            ("TYPICAL", s!("typical")),
            ("TYPICAL", s!("raise")),
            (INDOOR, s!("raise")),
            (INDOOR_ALONE, s!("raise")),
        ];
        for (part, entry) in passes {
            let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"));
            assert!(code.is_ok(), "{part}: {:?}", code.err());
        }
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }
}
