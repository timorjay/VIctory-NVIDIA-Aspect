//! Whether setting a pipeline ends the sample mask the title set before it
//! (`VICTORY_SAMPLE_MASK_RESET=1`; off by default; `crate::asked!`, so
//! `VICTORY_AB` can flip it while the title runs), and how the title orders
//! the two, for the frame line (diagnostics builds).
//!
//! The title sets a mask of the pixels of each 2x2 quad its draws may write
//! (`OMSetSampleMaskX`, `State::set_sample_mask`) to fade between an
//! object's levels of detail. Here a mask stays until the next mask or the
//! list's reset, through any pipeline set in between. On the console it is
//! said to hold only until the next pipeline is set: a mask the title means
//! for one pipeline's draws would then leave pixels out of later draws with
//! other pipelines here (a stipple of holes in what should be whole: a
//! candidate for the holes the player saw in the storm clouds). With the
//! switch a pipeline set ends the mask.
//!
//! What would show it wrong: a title that sets the mask first and the
//! pipeline after it, whose masks the switch would end before any draw. The
//! line counts both orders: masks ended by a pipeline after draws under them,
//! and before any ("undrawn"; many of these: the switch drops fades), and the
//! masked draws made today under a pipeline set after their mask ("carried":
//! what the switch changes).

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// `VICTORY_SAMPLE_MASK_RESET=1`: a pipeline set ends the sample mask.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_SAMPLE_MASK_RESET")
}

/// Per frame: masks set that leave pixels out; pipelines set over a mask
/// after a draw under it, and before any; masked draws (pipeline lookups)
/// under a pipeline set after their mask.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
const SET: usize = 0;
#[cfg(feature = "diagnostics")]
const AFTER_DRAW: usize = 1;
#[cfg(feature = "diagnostics")]
const UNDRAWN: usize = 2;
#[cfg(feature = "diagnostics")]
const CARRIED: usize = 3;

/// A mask that leaves pixels out was set.
pub(super) fn mask_set() {
    #[cfg(feature = "diagnostics")]
    COUNTS[SET].fetch_add(1, Ordering::Relaxed);
}

/// A pipeline was set while a mask that leaves pixels out was in force;
/// `drawn`: a draw was made under the mask since it was set.
pub(super) fn pipeline_over_mask(_drawn: bool) {
    #[cfg(feature = "diagnostics")]
    COUNTS[if _drawn { AFTER_DRAW } else { UNDRAWN }].fetch_add(1, Ordering::Relaxed);
}

/// A draw took its pipeline's masked twin under a mask set before its
/// pipeline.
pub(super) fn carried() {
    #[cfg(feature = "diagnostics")]
    COUNTS[CARRIED].fetch_add(1, Ordering::Relaxed);
}

/// The frame line's sample-mask part, when there were masks.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [set, after, undrawn, carried] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if set + after + undrawn + carried > 0.0 {
        tracing::info!(
            "sample masks per frame (VICTORY_SAMPLE_MASK_RESET {}): {set:.1} set leaving pixels out; a pipeline set over \
             one {after:.1} times after a draw under it, {undrawn:.1} before any (the switch ends those unused); masked \
             draws under a pipeline set after their mask {carried:.1} (pipeline lookups: what the switch changes)",
            if on() { "on" } else { "off" }
        );
    }
}
