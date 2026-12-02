//! Whether setting a pipeline ends the sample mask the title set before it
//! (`VICTORY_SAMPLE_MASK_RESET=1`; off by default; `crate::asked!`, so
//! `VICTORY_AB` can flip it while the title runs), and how the title orders
//! the two, for the frame line (diagnostics builds).
//!
//! The title sets a mask of the pixels of each 2x2 quad its draws may write
//! (`OMSetSampleMaskX`, `State::set_sample_mask`) to fade between an
//! object's levels of detail. Here a mask stays until the next mask or the
//! list's reset, through any pipeline set in between. On the console setting
//! a graphics pipeline puts the mask back to that pipeline's own (all four
//! pixels the same), so a mask holds only until the next pipeline, and a
//! title sets it after the pipeline. With the switch a pipeline set ends the
//! mask; the host pipeline already carries the title pipeline's own mask.
//!
//! What would show it wrong: a title that sets the mask first and the
//! pipeline after it, whose masks the switch would end before any draw. The
//! line counts both orders: masks ended by a pipeline after draws under them,
//! and before any ("undrawn"; many of these: the switch drops fades; a mask
//! whose twin is still being made counts here too), the same pipeline set
//! again over a mask (whether the console ends the mask then is not known),
//! and the masked draws made today under a pipeline set after their mask
//! ("carried": what the switch changes). And the draws under a mask that are
//! drawn whole: those whose pipeline has no pixel shader to discard with
//! (depth-only passes write depth for every pixel, where the console's mask
//! keeps depth out of the pixels it leaves out: with a depth pass ahead of the
//! colour pass, a checkerboard of holes), and those whose masked twin is not
//! made yet.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// `VICTORY_SAMPLE_MASK_RESET=1`: a pipeline set ends the sample mask.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_SAMPLE_MASK_RESET")
}

/// Per frame: masks set that leave pixels out; pipelines set over a mask
/// after a draw under it, and before any; the same pipeline set again over a
/// mask; masked draws (pipeline lookups) under a pipeline set after their
/// mask; draws under a mask drawn whole, without a pixel shader and for want
/// of the twin.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[cfg(feature = "diagnostics")]
const SET: usize = 0;
#[cfg(feature = "diagnostics")]
const AFTER_DRAW: usize = 1;
#[cfg(feature = "diagnostics")]
const UNDRAWN: usize = 2;
#[cfg(feature = "diagnostics")]
const SAME: usize = 3;
#[cfg(feature = "diagnostics")]
const CARRIED: usize = 4;
#[cfg(feature = "diagnostics")]
const WHOLE_NO_PIXEL: usize = 5;
#[cfg(feature = "diagnostics")]
const WHOLE_NO_TWIN: usize = 6;

/// A mask that leaves pixels out was set.
pub(super) fn mask_set() {
    #[cfg(feature = "diagnostics")]
    COUNTS[SET].fetch_add(1, Ordering::Relaxed);
}

/// A pipeline was set while a mask that leaves pixels out was in force;
/// `drawn`: a draw was made under the mask since it was set; `same`: the
/// pipeline set before it again.
pub(super) fn pipeline_over_mask(_drawn: bool, _same: bool) {
    #[cfg(feature = "diagnostics")]
    {
        COUNTS[if _drawn { AFTER_DRAW } else { UNDRAWN }].fetch_add(1, Ordering::Relaxed);
        if _same {
            COUNTS[SAME].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A draw took its pipeline's masked twin under a mask set before its
/// pipeline.
pub(super) fn carried() {
    #[cfg(feature = "diagnostics")]
    COUNTS[CARRIED].fetch_add(1, Ordering::Relaxed);
}

/// A draw under a mask took its whole pipeline: `pixel`, the pipeline has a
/// pixel shader (its masked twin is not made yet, or could not be).
#[cfg(feature = "diagnostics")]
pub(super) fn unmasked(pixel: bool) {
    COUNTS[if pixel { WHOLE_NO_TWIN } else { WHOLE_NO_PIXEL }].fetch_add(1, Ordering::Relaxed);
}

/// The frame line's sample-mask part, when there were masks.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [set, after, undrawn, same, carried, no_pixel, no_twin] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if set + after + undrawn + carried + no_pixel + no_twin > 0.0 {
        tracing::info!(
            "sample masks per frame (VICTORY_SAMPLE_MASK_RESET {}): {set:.1} set leaving pixels out; a pipeline set over \
             one {after:.1} times after a draw under it, {undrawn:.1} before any (the switch ends those unused), {same:.1} \
             of them the same pipeline again; masked draws under a pipeline set after their mask {carried:.1} (what the \
             switch changes); draws under a mask drawn whole: {no_pixel:.1} without a pixel shader (depth for every \
             pixel), {no_twin:.1} before their masked twin was made (pipeline lookups)",
            if on() { "on" } else { "off" }
        );
    }
}
