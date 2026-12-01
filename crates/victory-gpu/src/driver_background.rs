//! The driver's background shader work while the title runs.
//!
//! After pipelines are made or loaded, the driver compiles their shaders
//! again on threads of its own in this process ("D3D Background Thread"s) and
//! keeps the result in its own cache. Until it has done so for the
//! translations in use (after each change of them, or a session that ended
//! first), those threads take one or two processors for 9-15 minutes. On a
//! processor the title already fills, that costs the frame while the card's
//! own work stays the same. Measured in the source (RTX 3080, standing in the
//! world): 24.4-25.2 frames a second while that work ran, 26.4-27.2 once it
//! ended, the card's work a frame about 31 ms in both; switched every 20 s in
//! one run, 39.6 ms median frame with it allowed and 38.1 ms with it off.
//! What the driver has done stays done across the switches, so work allowed
//! in turns finishes all the same.
//!
//! `VICTORY_D3D12_BACKGROUND`:
//! - unset (or any other value): the driver works whenever it likes, as before;
//! - `0`: never (set when the device is made, in `host.rs`, as before);
//! - `world`: not while the world is drawn ([`WORLD_DRAWS`] draws a frame or
//!   more, by the frame line's draw count), allowed in loading screens and
//!   menus. Entered after [`ENTER`] counts of [`EVERY`] in a row, left after
//!   [`LEAVE`], so a cut or a menu over the world does not flip it.
//!
//! Diagnostics builds: named in `VICTORY_AB`, the work is allowed in the
//! phases that have it on and switched off in the others (whatever the
//! variable says), so one run measures both. It is set from a thread of its
//! own every [`EVERY`], so a phase's change reaches the driver within that.
//!
//! Source: TheGeogeo (`D3D12_BACKGROUND=world`); upstream trustno1-coder/VIctory-NVIDIA
//! PR #4727 switches the work off always.

use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Draws a frame from which the title is taken to draw the world: loading
/// screens and menus draw a few dozen.
const WORLD_DRAWS: f64 = 500.0;
/// How often the draws are counted and the mode set.
const EVERY: Duration = Duration::from_millis(500);
/// Counts in a row of the world before the work is switched off (1 s), and
/// of no world before it is allowed again (5 s).
const ENTER: u32 = 2;
const LEAVE: u32 = 10;

/// What `VICTORY_D3D12_BACKGROUND` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    /// The driver as it is (unset).
    Always,
    /// `0`: off from the device's making.
    Never,
    /// `world`: off while the world is drawn.
    OutsideWorld,
}

fn policy(variable: Option<&str>) -> Policy {
    match variable.map(str::trim) {
        Some("0") => Policy::Never,
        Some(v) if v.eq_ignore_ascii_case("world") => Policy::OutsideWorld,
        _ => Policy::Always,
    }
}

/// Whether the world is drawn, from the counts so far: entered after
/// [`ENTER`] counts in a row at [`WORLD_DRAWS`] or more a frame, left after
/// [`LEAVE`] below. A count without a frame changes nothing.
#[derive(Default)]
struct World {
    drawn: bool,
    in_a_row: u32,
}

impl World {
    fn count(&mut self, draws: u64, frames: u64) -> bool {
        if frames == 0 {
            return self.drawn;
        }
        let world = draws as f64 / frames as f64 >= WORLD_DRAWS;
        if world == self.drawn {
            self.in_a_row = 0;
        } else {
            self.in_a_row += 1;
            if self.in_a_row >= if world { ENTER } else { LEAVE } {
                self.drawn = world;
                self.in_a_row = 0;
            }
        }
        self.drawn
    }
}

/// Whether the work is allowed now: `VICTORY_AB`'s phase if it names the
/// switch, else the policy (outside the world only, with `world`).
fn allowed(phase: Option<bool>, policy: Policy, world: bool) -> bool {
    phase.unwrap_or(match policy {
        Policy::Always => true,
        Policy::Never => false,
        Policy::OutsideWorld => !world,
    })
}

/// `VICTORY_AB`'s phase for the work (diagnostics builds; `None`: not named).
fn phase() -> Option<bool> {
    #[cfg(feature = "diagnostics")]
    {
        crate::ab::pick("VICTORY_D3D12_BACKGROUND")
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        None
    }
}

fn named_in_ab() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        crate::ab::bit("VICTORY_D3D12_BACKGROUND").is_some()
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        false
    }
}

/// Starts the thread that sets the driver's background mode while the title
/// runs, when `world` or `VICTORY_AB` asks for one (nothing otherwise: `0` is
/// set when the device is made, and unset leaves the driver as it is).
pub(crate) fn start() {
    let policy = policy(std::env::var("VICTORY_D3D12_BACKGROUND").ok().as_deref());
    let ab = named_in_ab();
    if policy != Policy::OutsideWorld && !ab {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-driver-bg".into()).spawn(move || {
            let mut world = World::default();
            let mut now: Option<bool> = None;
            let (mut draws, mut frames) = (crate::list::draws_so_far(), crate::queue::presented());
            loop {
                std::thread::sleep(EVERY);
                let (d, f) = (crate::list::draws_so_far(), crate::queue::presented());
                let (new_draws, new_frames) = (d.saturating_sub(draws), f.saturating_sub(frames));
                let drawn = world.count(new_draws, new_frames);
                (draws, frames) = (d, f);
                let ab_phase = phase();
                let want = allowed(ab_phase, policy, drawn);
                if now != Some(want) && set_mode(want) {
                    if ab_phase.is_none() {
                        tracing::info!(
                            allowed = want,
                            draws_a_frame = new_draws.checked_div(new_frames).unwrap_or(0),
                            "the driver's background shader work (VICTORY_D3D12_BACKGROUND=world)"
                        );
                    }
                    now = Some(want);
                }
            }
        });
    });
}

/// Allows the driver's background work or switches it off; whether that took.
fn set_mode(allow: bool) -> bool {
    let Some(device6) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device6>().ok()) else {
        return false;
    };
    let mode = if allow {
        D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED
    } else {
        D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK
    };
    // SAFETY: a plain call on the host's device, no event, no out value.
    unsafe { device6.SetBackgroundProcessingMode(mode, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, None) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::{ENTER, LEAVE, Policy, World, allowed, policy};

    #[test]
    fn the_variable_names_the_policy() {
        assert_eq!(policy(None), Policy::Always);
        assert_eq!(policy(Some("1")), Policy::Always);
        assert_eq!(policy(Some("0")), Policy::Never);
        assert_eq!(policy(Some("world")), Policy::OutsideWorld);
        assert_eq!(policy(Some(" World ")), Policy::OutsideWorld);
        assert_eq!(policy(Some("anything")), Policy::Always, "an unknown value leaves the driver as it is");
    }

    #[test]
    fn with_world_the_work_stops_only_in_the_world() {
        assert!(allowed(None, Policy::OutsideWorld, false));
        assert!(!allowed(None, Policy::OutsideWorld, true));
        assert!(allowed(None, Policy::Always, true));
        assert!(!allowed(None, Policy::Never, false));
        assert!(allowed(Some(true), Policy::Never, true), "an A/B phase goes before the policy");
        assert!(!allowed(Some(false), Policy::Always, false));
    }

    #[test]
    fn the_world_is_entered_and_left_after_counts_in_a_row() {
        let mut world = World::default();
        // A loading screen: a few dozen draws a frame.
        assert!(!world.count(40 * 30, 30));
        for _ in 1..ENTER {
            assert!(!world.count(4_000 * 15, 15), "one count of the world is not enough");
        }
        assert!(world.count(4_000 * 15, 15));
        // A frame that drew little (a cut, a menu over the world) does not leave it.
        for _ in 1..LEAVE {
            assert!(world.count(20 * 15, 15));
        }
        // Back in the world before the count ran out: the count starts again.
        assert!(world.count(4_000 * 15, 15));
        for _ in 1..LEAVE {
            assert!(world.count(20 * 15, 15));
        }
        assert!(!world.count(20 * 15, 15), "left after enough counts in a row");
    }

    #[test]
    fn a_count_without_a_frame_changes_nothing() {
        let mut world = World::default();
        for _ in 0..ENTER {
            world.count(4_000 * 15, 15);
        }
        assert!(world.count(0, 0));
        assert!(world.count(1_000_000, 0), "no frame: no rate to judge by");
    }

    #[test]
    fn alternating_counts_never_flip_the_world() {
        let mut world = World::default();
        for _ in 0..100 {
            assert!(!world.count(4_000 * 15, 15));
            assert!(!world.count(20 * 15, 15));
        }
    }
}
