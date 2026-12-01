//! The swap chain's frame latency (`VICTORY_FRAME_LATENCY=<n>`, 1 to 16;
//! unset: DXGI's own, 3, and the swap chain made as before). Read once, when
//! the swap chain is made.
//!
//! With presents sent ahead (the relay) the host's `Present` is where a
//! title thread can stand waiting for the card at the end of a frame: DXGI
//! holds it while as many frames as the latency are queued and not shown
//! (`crate::cardwait` times it, "the host's Present"). With the switch the
//! swap chain is made waitable (`DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`,
//! also at `ResizeBuffers`, which must be given the flags it was made with)
//! with `SetMaximumFrameLatency(n)`, and the thread that presents waits for
//! its object right before each `Present` ([`wait`], from
//! `crate::cardwait::presenting`, which times both), as Microsoft's "Reduce
//! latency with DXGI 1.3 swap chains" does it before each frame.
//!
//! More than 3 lets the title run that many frames ahead of the screen (and
//! of the card, where the card is behind): more frames in flight, and as
//! many frames more between a press of a button and its picture, so not
//! without the player's OK. Fewer: the other way round. Whether it is the
//! latency that holds the title at all: "the host's Present" on the frame
//! line of `crate::cardwait`, and its frames not landed at a present.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, IDXGISwapChain3};

/// `VICTORY_FRAME_LATENCY`, if it is given (and a number of 1 to 16).
pub(crate) fn frames() -> Option<u32> {
    static N: OnceLock<Option<u32>> = OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("VICTORY_FRAME_LATENCY").ok()?.trim().parse::<u32>().ok().filter(|n| (1..=16).contains(n));
        if let Some(n) = n {
            tracing::info!(n, "the swap chain's frame latency is set (VICTORY_FRAME_LATENCY)");
        }
        n
    })
}

/// The flags the swap chain is made (and its buffers made again) with.
pub(super) fn flags() -> DXGI_SWAP_CHAIN_FLAG {
    if frames().is_some() { DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

/// The swap chain's waitable object (0: none).
static WAITABLE: AtomicUsize = AtomicUsize::new(0);

/// The swap chain was made (with [`flags`]): its latency set and its object
/// kept.
pub(super) fn made(swap_chain: &IDXGISwapChain3) {
    let Some(n) = frames() else {
        return;
    };
    // SAFETY: plain calls on our new swap chain, made waitable.
    let handle = unsafe {
        if let Err(e) = swap_chain.SetMaximumFrameLatency(n) {
            tracing::warn!(error = %e, n, "the swap chain's frame latency could not be set (VICTORY_FRAME_LATENCY): DXGI's own");
            return;
        }
        swap_chain.GetFrameLatencyWaitableObject()
    };
    let old = WAITABLE.swap(handle.0 as usize, Ordering::AcqRel);
    if old != 0 {
        // SAFETY: the object of a swap chain made before, ours to close.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(old as *mut std::ffi::c_void) };
    }
}

/// Before a `Present`: waits until the swap chain takes another frame (at
/// most [`MOST_MS`]), if [`frames`] made it waitable.
pub(crate) fn wait() {
    let handle = WAITABLE.load(Ordering::Acquire);
    if handle == 0 {
        return;
    }
    // SAFETY: the swap chain's object, open while it lives.
    let waited = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle as *mut std::ffi::c_void, MOST_MS) };
    if waited != windows_sys::Win32::Foundation::WAIT_OBJECT_0 {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(waited, "a present waited {MOST_MS} ms for the swap chain to take a frame (VICTORY_FRAME_LATENCY): it went on");
        }
    }
}

/// The most a present waits for the swap chain (a window not shown takes no
/// frames).
const MOST_MS: u32 = 250;

#[cfg(test)]
mod tests {
    #[test]
    fn without_the_switch_nothing_waits() {
        // (The switch is not set in tests: nothing was made waitable.)
        if super::frames().is_none() {
            assert_eq!(super::flags().0, 0);
            super::wait();
        }
    }
}
