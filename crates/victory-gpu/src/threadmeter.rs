//! The busiest threads of the process since the last look (diagnostics,
//! list item P1), logged every sixth memory line (about every 30 s).
//!
//! Runs land in one of two CPU states, about 480 or about 900-1,200 ms of
//! processor time a frame over all threads, and the runtime's own cost lines
//! explain little of the difference; the user/kernel split puts nearly all
//! of it in user mode. This line says whose it is: each thread's processor
//! cycles since the last look (as cores' worth of the interval), its name or
//! where it started (module + offset), its priority and the processors it may
//! run on. The title's pinned job threads show as unnamed threads starting in
//! the title's image with masks such as 0xff or 0x1f00.
//! `VICTORY_THREAD_METER=0` leaves it out.
//!
//! The look itself ([`look`]) is in every build: the overlay
//! (`VICTORY_OVERLAY`, `host/overlay.rs`) shows the three busiest threads
//! from looks of its own, once a second on a thread of its own.

use std::collections::HashMap;
#[cfg(feature = "diagnostics")]
use std::sync::Mutex;

/// A thread's cycles at the last look.
#[cfg(feature = "diagnostics")]
static LAST: Mutex<Option<(HashMap<u32, u64>, u64)>> = Mutex::new(None);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationThread(
        thread: *mut std::ffi::c_void,
        class: i32,
        out: *mut std::ffi::c_void,
        len: u32,
        returned: *mut u32,
    ) -> i32;
}

/// `THREAD_BASIC_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct Basic {
    exit_status: i32,
    teb: usize,
    process: usize,
    thread: usize,
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_METER").is_none_or(|v| v != "0"))
}

/// `module+offset` of `address`, or the address.
fn place(address: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: looks up the module holding an address, without a reference.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    } != 0;
    if !found || module.is_null() {
        return format!("{address:#x}");
    }
    let mut name = [0u16; 260];
    // SAFETY: a buffer of the size given.
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned();
    format!("{file}+{:#x}", address - module as usize)
}

/// The process's threads at a look, by id: each one's processor cycles so
/// far (as `QueryThreadCycleTime` counts them), then its name or where it
/// started (module + offset), its base priority and the processors it may
/// run on.
pub(crate) type Look = (HashMap<u32, u64>, HashMap<u32, (String, i32, usize)>);

/// Takes a [`Look`]: a snapshot of the system's threads, and for each of
/// ours a handle opened for a few queries and closed. `None`: no snapshot.
pub(crate) fn look() -> Option<Look> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetThreadDescription, OpenThread, THREAD_QUERY_INFORMATION,
    };
    /// `ThreadBasicInformation`, `ThreadQuerySetWin32StartAddress`.
    const BASIC: i32 = 0;
    const START: i32 = 9;
    let mut now: HashMap<u32, u64> = HashMap::new();
    // (cycles, name or start, priority, mask)
    let mut about: HashMap<u32, (String, i32, usize)> = HashMap::new();
    // SAFETY: a snapshot of our own process, walked with a sized entry;
    // handles opened here are closed; names are freed as the system asks.
    unsafe {
        let own = GetCurrentProcessId();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == own {
                let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut cycles = 0;
                    QueryThreadCycleTime(thread, &mut cycles);
                    now.insert(entry.th32ThreadID, cycles);
                    let mut basic = Basic::default();
                    NtQueryInformationThread(
                        thread,
                        BASIC,
                        (&raw mut basic).cast(),
                        size_of::<Basic>() as u32,
                        std::ptr::null_mut(),
                    );
                    let mut name = std::ptr::null_mut();
                    let mut text = String::new();
                    if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                        text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                        LocalFree(name.cast());
                    }
                    if text.is_empty() {
                        let mut start = 0usize;
                        NtQueryInformationThread(thread, START, (&raw mut start).cast(), 8, std::ptr::null_mut());
                        text = place(start);
                    }
                    CloseHandle(thread);
                    // The base priority relative to the process's class, as
                    // SetThreadPriority takes it, but time-critical and idle,
                    // which the kernel keeps as 16 and -16.
                    about.insert(entry.th32ThreadID, (text, basic.base_priority, basic.affinity));
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    Some((now, about))
}

/// Logs the threads that used the most processor time since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn log() {
    let Some((now, about)) = look() else { return };
    let tsc = unsafe { std::arch::x86_64::_rdtsc() };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let Some((before, then)) = last.replace((now.clone(), tsc)) else {
        return;
    };
    let span = tsc.saturating_sub(then).max(1) as f64;
    let mut busy: Vec<(f64, u32)> = now
        .iter()
        .map(|(&id, &c)| ((c.saturating_sub(*before.get(&id).unwrap_or(&0))) as f64 / span, id))
        .filter(|&(cores, _)| cores >= 0.02)
        .collect();
    busy.sort_by(|a, b| b.0.total_cmp(&a.0));
    let total: f64 = busy.iter().map(|b| b.0).sum();
    let top: Vec<String> = busy
        .iter()
        .take(16)
        .map(|&(cores, id)| {
            let (name, priority, mask) = about.get(&id).cloned().unwrap_or_default();
            let priority = match priority {
                16.. => "time-critical".to_owned(),
                ..=-16 => "idle".to_owned(),
                p => format!("{p:+}"),
            };
            format!("{cores:.2} {name} [{id}] {priority} {mask:#x}")
        })
        .collect();
    tracing::info!(
        "threads busiest since the last look, in cores (of {:.1} on threads busier than 2%; priority, \
         processors): {}",
        total,
        top.join("; ")
    );
}
