//! The switches of the cheaper paths of calls the title makes on its own
//! threads (`docs/hle-hot-calls.md`), one per family of calls, each off
//! unless asked for, and the count of each path taken (diagnostics, in the
//! frame-rate line: `victory_gpu::titlecalls`).

/// A switch that is off unless its variable is set and not `0`, read once;
/// with `VICTORY_AB` naming it (diagnostics builds), on and off while the
/// title runs. As victory-gpu's `asked!`, for this crate.
macro_rules! asked {
    ($name:literal) => {{
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            static BIT: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
            match BIT.get_or_init(|| match victory_gpu::switch_bit($name) {
                Some(bit) => Err(bit),
                None => Ok(std::env::var_os($name).is_some_and(|v| v != "0")),
            }) {
                Ok(on) => *on,
                Err(bit) => victory_gpu::switch_on(*bit),
            }
        }
        #[cfg(not(all(windows, feature = "diagnostics")))]
        {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| std::env::var_os($name).is_some_and(|v| v != "0"))
        }
    }};
}
pub(crate) use asked;

/// A cheaper path taken, for the count.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fast {
    /// `VICTORY_HLE_FAST_WAIT`.
    Dispatch,
    /// `VICTORY_HLE_FAST_THREAD`.
    Priority,
}

/// Counts `kind` for the frame-rate line; nothing without diagnostics.
#[inline(always)]
pub(crate) fn taken(kind: Fast) {
    #[cfg(all(windows, feature = "diagnostics"))]
    victory_gpu::titlecalls::fast(match kind {
        Fast::Dispatch => victory_gpu::titlecalls::Fast::Dispatch,
        Fast::Priority => victory_gpu::titlecalls::Fast::Priority,
    });
    #[cfg(not(all(windows, feature = "diagnostics")))]
    let _ = kind;
}

/// An enqueue of DirectStorage with `VICTORY_DSTORAGE_BATCH`: one that took
/// no scheduler's lock (`avoided`), or one that took it to look at its lane
/// again; for the frame-rate line, nothing without diagnostics.
#[inline(always)]
pub(crate) fn dstorage(avoided: bool) {
    #[cfg(all(windows, feature = "diagnostics"))]
    victory_gpu::titlecalls::dstorage(avoided);
    #[cfg(not(all(windows, feature = "diagnostics")))]
    let _ = avoided;
}
