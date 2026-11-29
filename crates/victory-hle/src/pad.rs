//! Diagnostics: a deliberate delay inside one function the title calls
//! (`VICTORY_PAD_HLE=<function>:<us>`; off unless asked for; `<us>` left out
//! is 0). A spin of so many microseconds at the function's start, so that a
//! run shows how much of a title thread's time reaches the frame (the delay
//! test of `docs/hle-hot-calls.md`, after `VICTORY_PAD_US`, which asks the
//! same of the thread that prepares our submissions). With `VICTORY_AB`
//! naming `VICTORY_PAD_HLE`: the delay asked for (100 us if none is given)
//! and none, phase by phase. Logged with the frame-rate line, in ms a frame
//! and calls (`victory_gpu::titlecalls`). Never for play.
//!
//! Which functions can be named:
//! - any the title imports by name, ours or the host's (`Sleep`,
//!   `WaitForSingleObject`, `QueryPerformanceCounter`, `XMemAlloc`,
//!   `QueryApiImpl`...), and any it looks up with `GetProcAddress`: the
//!   import is bound to a stub of ours ([`bound`]) that spins and then jumps
//!   to the function with every argument register as it was;
//! - methods of our runtime objects, which are no imports, by the names in
//!   `docs/hle-hot-calls.md` (`XTaskQueueDispatch`, `XAsyncGetStatus`,
//!   `GetCurrentReading`, `DStorageEnqueueRequest`, `DStorageSubmit`):
//!   [`here`] at their start.
//!
//! The stub has no unwind information of its own: a stack walk that starts
//! inside the spin (a sampling profiler) may stop there. Once it has jumped
//! on, nothing of it is left on the stack.

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) use imp::{bound, here, wanted};

/// Without diagnostics: nothing is asked for.
#[cfg(not(all(windows, feature = "diagnostics")))]
#[inline(always)]
pub(crate) fn wanted() -> bool {
    false
}

/// Without diagnostics: nothing is padded.
#[cfg(not(all(windows, feature = "diagnostics")))]
#[inline(always)]
pub(crate) fn here(_name: &'static str) {}

/// See [`here`].
#[cfg(not(all(windows, feature = "diagnostics")))]
#[inline(always)]
pub(crate) fn bound(_name: &str, address: usize) -> usize {
    address
}

/// `VICTORY_PAD_HLE`'s text: the function's name and the microseconds
/// (`<function>:<us>`, or `<function>` alone for 0); `None` for an empty
/// name or a number that is none.
#[cfg_attr(not(all(windows, feature = "diagnostics")), allow(dead_code))]
fn parse(text: &str) -> Option<(String, u64)> {
    let text = text.trim();
    let (name, us) = match text.rsplit_once(':') {
        Some((name, us)) => (name.trim(), us.trim().parse().ok()?),
        None => (text, 0),
    };
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| (name.to_owned(), us))
}

/// The delay now: `us` as asked, or with `VICTORY_AB` naming the switch
/// (`ab`: on or off now), 100 or `us`, and 0.
#[cfg_attr(not(all(windows, feature = "diagnostics")), allow(dead_code))]
fn now(us: u64, ab: Option<bool>) -> u64 {
    match ab {
        Some(true) if us == 0 => 100,
        Some(true) => us,
        Some(false) => 0,
        None => us,
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
mod imp {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// What `VICTORY_PAD_HLE` names, read once.
    fn asked() -> Option<&'static (&'static str, u64)> {
        static ASKED: OnceLock<Option<(&'static str, u64)>> = OnceLock::new();
        ASKED
            .get_or_init(|| {
                let text = std::env::var("VICTORY_PAD_HLE").ok()?;
                let Some((name, us)) = super::parse(&text) else {
                    tracing::warn!(value = %text, "VICTORY_PAD_HLE: not <function>:<us>; nothing is padded");
                    return None;
                };
                let name: &'static str = Box::leak(name.into_boxed_str());
                victory_gpu::titlecalls::hle_pad_named(name);
                tracing::info!(function = name, us, "a delay in this function on every call (VICTORY_PAD_HLE)");
                Some((name, us))
            })
            .as_ref()
    }

    /// Whether `VICTORY_PAD_HLE` names a function.
    pub(crate) fn wanted() -> bool {
        asked().is_some()
    }

    /// Spins as asked, now; the last error the caller may ask for stays.
    fn spin(us: u64) {
        let us = super::now(us, victory_gpu::switched("VICTORY_PAD_HLE"));
        if us == 0 {
            return;
        }
        // SAFETY: plain queries of this thread's own.
        let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        let _pad = victory_gpu::timeline::span("a delay asked for in a function the title calls (VICTORY_PAD_HLE)");
        victory_gpu::titlecalls::hle_padded(victory_gpu::titlecalls::spin(us));
        // SAFETY: as above.
        unsafe { windows_sys::Win32::Foundation::SetLastError(error) };
    }

    /// At the start of our runtime method `name` (no import): the delay, if
    /// `VICTORY_PAD_HLE` names it.
    pub(crate) fn here(name: &'static str) {
        if let Some(&(asked, us)) = asked()
            && asked == name
        {
            spin(us);
        }
    }

    /// The function the stub goes on to.
    static REAL: AtomicUsize = AtomicUsize::new(0);

    /// Called by [`stub`], with the caller's argument registers saved.
    extern "system" fn spin_in_stub() {
        if let Some(&(_, us)) = asked() {
            spin(us);
        }
    }

    /// Spins, then goes on to [`REAL`] with every argument register (`rcx`,
    /// `rdx`, `r8`, `r9`, `xmm0`-`xmm3`) and the stack as the caller left
    /// them: whatever the function's arguments are, it gets them, and returns
    /// to the caller itself.
    #[unsafe(naked)]
    unsafe extern "system" fn stub() {
        core::arch::naked_asm!(
            // On entry rsp is 8 past a multiple of 16 (the return address).
            "push rcx",
            "push rdx",
            "push r8",
            "push r9",
            // 32 bytes of home space, 64 for the vector registers, 8 to align.
            "sub rsp, 0x68",
            "movdqu [rsp + 0x20], xmm0",
            "movdqu [rsp + 0x30], xmm1",
            "movdqu [rsp + 0x40], xmm2",
            "movdqu [rsp + 0x50], xmm3",
            "call {spin}",
            "movdqu xmm0, [rsp + 0x20]",
            "movdqu xmm1, [rsp + 0x30]",
            "movdqu xmm2, [rsp + 0x40]",
            "movdqu xmm3, [rsp + 0x50]",
            "add rsp, 0x68",
            "pop r9",
            "pop r8",
            "pop rdx",
            "pop rcx",
            "jmp qword ptr [rip + {real}]",
            spin = sym spin_in_stub,
            real = sym REAL,
        )
    }

    /// What the title's import (or `GetProcAddress` lookup) of `name`, found
    /// at `address`, is bound to: the address itself, or, if
    /// `VICTORY_PAD_HLE` names the function, the stub that spins first. One
    /// function's address only: another import of the name that the host
    /// has elsewhere (a forwarder's) stays as it is, logged once.
    pub(crate) fn bound(name: &str, address: usize) -> usize {
        let Some(&(asked, _)) = asked() else {
            return address;
        };
        if asked != name || address == 0 {
            return address;
        }
        match REAL.compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {}
            Err(real) if real == address => {}
            Err(real) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        function = name,
                        padded = format_args!("{real:#x}"),
                        not = format_args!("{address:#x}"),
                        "VICTORY_PAD_HLE: the function is also found at another address, which is not padded"
                    )
                });
                return address;
            }
        }
        stub as *const () as usize
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        extern "system" fn sum(a: u64, b: u64, c: u64, d: u64, e: f64, f: u64) -> f64 {
            (a + b * 10 + c * 100 + d * 1000 + f * 10000) as f64 + e
        }

        /// The stub passes every kind of argument on, registers and stack
        /// alike, and the result comes back. (Nothing is asked of the
        /// environment here, so it spins for nothing.)
        #[test]
        fn the_stub_passes_arguments_and_the_result_through() {
            REAL.store(sum as *const () as usize, Ordering::Release);
            // SAFETY: the stub goes on to `sum`, which has this signature.
            let padded: extern "system" fn(u64, u64, u64, u64, f64, u64) -> f64 =
                unsafe { std::mem::transmute(stub as *const ()) };
            assert_eq!(padded(1, 2, 3, 4, 0.5, 5), 54321.5);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_names_a_function_and_microseconds() {
        assert_eq!(parse("Sleep:250"), Some(("Sleep".into(), 250)));
        assert_eq!(parse(" WaitForSingleObjectEx : 40 "), Some(("WaitForSingleObjectEx".into(), 40)));
        assert_eq!(parse("XTaskQueueDispatch"), Some(("XTaskQueueDispatch".into(), 0)));
        assert_eq!(parse("Sleep:ms"), None);
        assert_eq!(parse(":10"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("two words:5"), None);
    }

    #[test]
    fn a_b_phases_turn_the_delay_on_and_off() {
        assert_eq!(now(250, None), 250);
        assert_eq!(now(0, None), 0);
        assert_eq!(now(250, Some(true)), 250);
        assert_eq!(now(0, Some(true)), 100);
        assert_eq!(now(250, Some(false)), 0);
    }
}
