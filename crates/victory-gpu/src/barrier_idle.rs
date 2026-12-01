//! The title's barriers with nothing recorded since the last
//! (`VICTORY_BARRIER_IDLE=1`; off by default; with `VICTORY_AB` naming it,
//! on and off while the title runs).
//!
//! Each of the title's barrier groups and pipeline syncs is recorded as a
//! wait for every earlier shader write (`crate::list` `barrier_groups`,
//! `sync`): 750 to 940 a frame in the player's session of 1 Dec. Where the
//! title's work between two of them is dropped, they stand back to back on
//! the host list, and the second orders nothing the first did not. That is
//! the work of the ray-tracing passes that stays off while rays find
//! nothing: the structure builder's stages (255 dropped dispatches in a
//! saved frame of the session; the builder orders its stages by the title's
//! barriers alone) and the shaders of the launcher's ray-tracing list
//! (`VICTORY_SKIP_PIPELINES`: 355 to 947 dropped calls in the session's
//! saved frames). With the switch such a barrier is not recorded.
//!
//! What counts as recorded is decided at the title's calls, not at our
//! commands: every call that reaches a list's host list marks it
//! (`crate::list::host_list`, `with_state`), except the state setters that
//! keep their state for the next draw or dispatch (tables, constants, root
//! views, the pipeline, heaps, index and vertex buffers, the sample mask)
//! and the dispatches dropped before they record anything
//! (`crate::draw::State::drops_early`). A list's new host list (a reset, a
//! cut at a wait) starts marked. So the picture is the same: only a barrier
//! with no command of any kind before it since the last is left out.
//!
//! Counted in diagnostics builds (the line "waits for every earlier shader
//! write"): the barriers found idle, whether or not the switch is on, and
//! those left out.

/// Whether idle barriers are left out (asked at each barrier, so that
/// `VICTORY_AB` can turn it on and off).
fn on() -> bool {
    crate::asked!("VICTORY_BARRIER_IDLE")
}

/// Whether one of the title's barriers is to be recorded, `work` telling
/// whether the list may have commands since the last one it recorded.
pub(crate) fn wanted(work: bool) -> bool {
    if work {
        return true;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::WaitsIdle, 1);
    if !on() {
        return true;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::WaitsLeftOut, 1);
    false
}
