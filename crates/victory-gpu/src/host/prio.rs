//! How the system shares the card between us and the other programs drawing
//! on it (`VICTORY_QUEUE_HIGH=1`; off by default).
//!
//! In the source, over 61 runs of the same scene the twelve unchanged passes
//! took anywhere from 24 to 52 ms a frame for the same work, and the slow
//! runs were those with a browser, chat programs, device helpers or a build
//! busy beside the title: every pass slowed, the long dispatches most, which
//! is what sharing the card in time slices looks like.
//!
//! With the switch on, the drawing queue is made at high priority
//! (`D3D12_COMMAND_QUEUE_PRIORITY_HIGH`) and the process asks for the high
//! class in the card's scheduler (`D3DKMTSetProcessSchedulingPriorityClass`,
//! which needs no administrator's rights; only the real-time class does).
//! The entry point is looked up in `gdi32.dll` at run time, so no further
//! feature of the `windows` crates is needed. Read once, when the device is
//! made: a queue's priority cannot change after it is made, so not by
//! `VICTORY_AB`.
//!
//! Source: trustno1-coder/VIctory-NVIDIA PR #4655 by 101Leafy (not merged
//! there), where both are on by default under two variables
//! (`VICTORY_QUEUE_HIGH=0`, `VICTORY_GPU_PRIO`); here one switch, off.

use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_QUEUE_PRIORITY_HIGH, D3D12_COMMAND_QUEUE_PRIORITY_NORMAL};

/// Whether `VICTORY_QUEUE_HIGH` is on (set, and not `0`). Read once.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_HIGH").is_some_and(|v| v != "0"))
}

/// The priority the drawing queue is made with: high with the switch on,
/// else normal, as before (the field's default).
pub(super) fn drawing_queue() -> i32 {
    if on() {
        tracing::info!("the drawing queue is made at high priority (VICTORY_QUEUE_HIGH)");
        D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0
    } else {
        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0
    }
}

/// With the switch on, puts the process in the high class of the card's
/// scheduler, once; a line in the log says what the system answered. Off:
/// nothing.
pub(super) fn process_class() {
    if !on() {
        return;
    }
    // D3DKMT_SCHEDULINGPRIORITYCLASS: 2 normal, 3 above normal, 4 high, 5
    // real time (which needs an administrator).
    const HIGH: i32 = 4;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    type SetClass = unsafe extern "system" fn(*mut core::ffi::c_void, i32) -> i32;
    // SAFETY: the system's own library, from System32, and its entry point by
    // its name and signature (a process handle and a class, an NTSTATUS
    // back); the handle is the current process's pseudo handle.
    let status = unsafe {
        let gdi = LoadLibraryExA(c"gdi32.dll".as_ptr().cast(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if gdi.is_null() {
            None
        } else {
            GetProcAddress(gdi, c"D3DKMTSetProcessSchedulingPriorityClass".as_ptr().cast())
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, SetClass>(f)(GetCurrentProcess(), HIGH))
        }
    };
    match status {
        Some(status) => tracing::info!(
            class = HIGH,
            status = format_args!("{status:#x}"),
            "the process asked for the high class in the card's scheduler (VICTORY_QUEUE_HIGH; status 0: given)"
        ),
        None => tracing::warn!("the card's scheduler class could not be asked for: no such entry in gdi32.dll"),
    }
}
