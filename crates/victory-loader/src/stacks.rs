//! Where every thread is: `VICTORY_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use std::ptr::null_mut;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate};

/// Reads `VICTORY_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("VICTORY_STACKS") else {
        return;
    };
    let times = schedule(&list);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for at in times {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// The times in a `VICTORY_STACKS` list (seconds, comma-separated), in
/// order. Negative times are now; times no `Duration` holds (`inf`, `NaN`,
/// `1e20`) are left out instead of panicking the dump thread.
fn schedule(list: &str) -> Vec<std::time::Duration> {
    let mut times: Vec<_> = list
        .split(',')
        .filter_map(|t| t.trim().parse::<f64>().ok())
        .filter(|t| !t.is_nan())
        .filter_map(|t| std::time::Duration::try_from_secs_f64(t.max(0.0)).ok())
        .collect();
    times.sort();
    times
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// The ids of this process's threads but the caller's.
pub(crate) fn other_threads() -> Vec<u32> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids
}

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context is read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    let ids = other_threads();
    eprintln!("VIctory: stacks of {} threads", ids.len());
    for id in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, (priority, base, affinity)) = frames_of(thread);
        eprintln!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base}) affinity {affinity:#x}",
            name_of(thread),
            locate(start_of(thread))
        );
        for (i, pc) in frames.into_iter().enumerate() {
            eprintln!("    #{i:<2} {}", locate(pc as usize));
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
}

/// The thread's frames and its current and base scheduling priority (0-31).
pub(crate) fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32, usize)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    // (Before the suspend: nothing may allocate while the thread is held.)
    copy_ready();
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // Suspended first: a running thread may exit and free its TEB between
    // the query and the read below.
    // SAFETY: a thread of this process that is not this one.
    if unsafe { SuspendThread(thread) } == u32::MAX {
        return (frames, (0, 0, 0));
    }
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        // SAFETY: suspended above.
        unsafe { ResumeThread(thread) };
        return (frames, (0, 0, 0));
    }
    // SAFETY: the TEB of a suspended thread of this process: its NT_TIB
    // holds the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: reads and resumes the thread suspended above; nothing until
    // the resume allocates or takes a lock the thread could hold besides
    // the unwinder's own.
    unsafe {
        if GetThreadContext(thread, &mut context.0) != 0 {
            unwind_copied(context.0, low, high, &mut frames);
        }
        ResumeThread(thread);
    }
    (frames, (info.priority, info.base_priority, info.affinity))
}

/// Bytes of a sampled thread's stack copied for [`unwind_copied`]: frames
/// above this are not reached (40 frames rarely span more).
const COPY: usize = 512 << 10;
/// Zeros after the copy: what the unwinder reads past the thread's stack
/// base lands there (and reads a return address of 0, which ends the walk).
const GUARD: usize = 64 << 10;

thread_local! {
    /// The sampling thread's copy buffer, made before any thread is
    /// suspended (nothing may allocate while one is: it may hold the heap).
    static COPIED: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Makes [`COPIED`] ready; call before suspending a thread.
fn copy_ready() {
    COPIED.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() < COPY + GUARD {
            c.resize(COPY + GUARD, 0);
        }
    });
}

/// The registers a frame or a saved value may point into the stack with.
fn stack_registers(c: &mut CONTEXT) -> [&mut u64; 9] {
    [&mut c.Rsp, &mut c.Rbp, &mut c.Rbx, &mut c.Rsi, &mut c.Rdi, &mut c.R12, &mut c.R13, &mut c.R14, &mut c.R15]
}

/// A register of `c` by its number in unwind data (0 RAX .. 15 R15).
fn register(c: &CONTEXT, n: u8) -> u64 {
    match n {
        0 => c.Rax,
        1 => c.Rcx,
        2 => c.Rdx,
        3 => c.Rbx,
        4 => c.Rsp,
        5 => c.Rbp,
        6 => c.Rsi,
        7 => c.Rdi,
        8 => c.R8,
        9 => c.R9,
        10 => c.R10,
        11 => c.R11,
        12 => c.R12,
        13 => c.R13,
        14 => c.R14,
        _ => c.R15,
    }
}

/// The frame register a function's unwind data names (0: none; 0xff: data
/// this does not read), following chained unwind data: a chained part names
/// none of its own, and the unwinder takes the frame register from the part
/// that has one (a walk that checked only the first part read through a
/// register that held 6, in run title-prof of 2026-11-29).
fn frame_register_of(image: u64, entry: *const windows_sys::Win32::System::Diagnostics::Debug::IMAGE_RUNTIME_FUNCTION_ENTRY) -> u8 {
    /// UNWIND_INFO's flag: chained unwind data follows the codes.
    const CHAININFO: u8 = 4;
    // SAFETY: `entry` is the image's own RUNTIME_FUNCTION.
    let mut info = unsafe { (*entry).Anonymous.UnwindInfoAddress };
    for _ in 0..8 {
        if info & 1 != 0 {
            return 0xff;
        }
        let at = (image + u64::from(info)) as *const u8;
        // SAFETY: UNWIND_INFO in the image: byte 0 version and flags (flags in
        // the high 5 bits), byte 2 the count of 2-byte codes, byte 3 the frame
        // register in the low nibble; with CHAININFO a RUNTIME_FUNCTION
        // follows the codes, their count rounded up to even.
        unsafe {
            let register = *at.add(3) & 0x0f;
            if register != 0 {
                return register;
            }
            if (*at >> 3) & CHAININFO == 0 {
                return 0;
            }
            let codes = (usize::from(*at.add(2)) + 1) & !1;
            let chained = at.add(4 + 2 * codes).cast::<windows_sys::Win32::System::Diagnostics::Debug::IMAGE_RUNTIME_FUNCTION_ENTRY>();
            info = chained.read_unaligned().Anonymous.UnwindInfoAddress;
        }
    }
    0xff
}

/// [`unwind_into`] for a suspended thread whose stack is `low..high`, over a
/// copy of its live part: `RtlVirtualUnwind` reads saved registers at
/// offsets from the stack pointer or a frame register, and the bounds check
/// of the stack pointer alone let it read past the stack's base into
/// reserved memory, which crashed the process inside the sampler
/// (`VICTORY_PROFILE`, run prof-pack-on of 2026-11-28: a read of reserved
/// memory 15 KiB above the sampled stack pointer). Here every stack read
/// lands in the copy or the zeros after it; a frame register that points
/// elsewhere ends the walk. The return addresses are the thread's own.
/// Pushes no more than `MAX_FRAMES` (`frames` has that capacity) and
/// allocates nothing ([`copy_ready`] first).
fn unwind_copied(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    let mut aligned = crate::crash::Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    let rsp = context.Rsp as usize;
    if rsp < low || rsp >= high {
        return;
    }
    COPIED.with(|c| {
        let mut c = c.borrow_mut();
        let n = (high - rsp).min(COPY);
        // SAFETY: `[rsp, high)` is the committed part of a suspended thread's
        // stack, and `n` bytes fit the buffer ([`copy_ready`]).
        unsafe { std::ptr::copy_nonoverlapping(rsp as *const u8, c.as_mut_ptr(), n) };
        c[n..n + GUARD].fill(0);
        let base = c.as_ptr() as u64;
        let (real, copy) = ((rsp as u64, (rsp + n) as u64), (base, base + (n + GUARD) as u64));
        // Values pointing into the live stack go to the same place in the copy.
        let rebase = |c: &mut CONTEXT| {
            for r in stack_registers(c) {
                if *r >= real.0 && *r < real.1 {
                    *r = *r - real.0 + base;
                }
            }
        };
        rebase(context);
        let inside = |v: u64| v >= copy.0 && v + 8 <= copy.1;
        while frames.len() < MAX_FRAMES {
            if !inside(context.Rsp) {
                break;
            }
            let mut image = 0;
            // SAFETY: looks up the function table entry covering `Rip`, if any.
            let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
            if entry.is_null() {
                // SAFETY: `Rsp` is inside the copy.
                context.Rip = unsafe { (context.Rsp as *const u64).read() };
                context.Rsp += 8;
            } else {
                // The frame register, if the function has one: it must point
                // into the copy, or the unwinder would read through it.
                let frame_register = frame_register_of(image, entry);
                if frame_register == 0xff || (frame_register != 0 && !inside(register(context, frame_register))) {
                    break;
                }
                let (mut data, mut frame) = (null_mut(), 0);
                // SAFETY: `entry` belongs to `image`; the context is our copy,
                // and its stack and frame register point into the buffer.
                unsafe {
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        image,
                        context.Rip,
                        entry,
                        context,
                        &mut data,
                        &mut frame,
                        null_mut(),
                    )
                };
            }
            if context.Rip == 0 {
                break;
            }
            frames.push(context.Rip);
            // Saved registers restored from the copy hold live-stack addresses.
            rebase(context);
        }
    });
}

pub(crate) fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

pub(crate) fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_threads_stack_unwinds_to_its_start() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let parked = std::thread::spawn(move || {
            // SAFETY: plain query.
            tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            stop_rx.recv().ok();
        });
        let id = rx.recv().unwrap();
        // SAFETY: a thread of this process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        assert!(!thread.is_null());
        let (frames, _) = frames_of(thread);
        // Waiting in the kernel, several frames down from the thread start.
        assert!(frames.len() >= 3, "{frames:?}");
        assert!(start_of(thread) != 0);
        // SAFETY: opened above.
        unsafe { CloseHandle(thread) };
        dump_stacks();
        stop_tx.send(()).unwrap();
        parked.join().unwrap();
    }

    /// The walk over a copy of the stack ([`unwind_copied`]) finds the same
    /// frames as the walk over the stack itself, for a parked thread some
    /// frames deep.
    #[test]
    fn a_copied_stack_unwinds_as_the_stack_does() {
        #[inline(never)]
        fn deep(n: u32, tx: &std::sync::mpsc::Sender<u32>, stop: &std::sync::mpsc::Receiver<()>) -> u32 {
            if n == 0 {
                // SAFETY: plain query.
                tx.send(unsafe { GetCurrentThreadId() }).unwrap();
                stop.recv().ok();
                return 0;
            }
            std::hint::black_box(deep(n - 1, tx, stop)) + 1
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let parked = std::thread::spawn(move || deep(12, &tx, &stop_rx));
        let id = rx.recv().unwrap();
        // SAFETY: a thread of this process.
        let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
        assert!(!thread.is_null());
        copy_ready();
        // SAFETY: suspended, its context read, its TEB's stack bounds read
        // (as `frames_of`), both walks done, then resumed.
        let (direct, copied) = unsafe {
            assert_ne!(SuspendThread(thread), u32::MAX);
            let mut info: BasicInfo =
                BasicInfo { exit_status: 0, teb: std::ptr::null(), client_id: [0; 2], affinity: 0, priority: 0, base_priority: 0 };
            let status = NtQueryInformationThread(
                thread,
                ThreadBasicInformation,
                (&raw mut info).cast(),
                size_of::<BasicInfo>() as u32,
                std::ptr::null_mut(),
            );
            assert_eq!(status, 0);
            let (high, low) = (info.teb.add(1).read(), info.teb.add(2).read());
            let mut context = Aligned(std::mem::zeroed());
            context.0.ContextFlags = CONTEXT_FULL_AMD64;
            assert_ne!(GetThreadContext(thread, &mut context.0), 0);
            let (mut direct, mut copied) = (Vec::with_capacity(MAX_FRAMES), Vec::with_capacity(MAX_FRAMES));
            crate::crash::unwind_into(context.0, low, high, &mut direct);
            unwind_copied(context.0, low, high, &mut copied);
            ResumeThread(thread);
            (direct, copied)
        };
        assert!(direct.len() > 12, "{direct:?}");
        assert_eq!(copied, direct);
        // SAFETY: opened above.
        unsafe { CloseHandle(thread) };
        stop_tx.send(()).unwrap();
        assert_eq!(parked.join().unwrap(), 12);
    }

    /// Times no `Duration` holds are left out instead of panicking the dump
    /// thread (`from_secs_f64` panicked on `inf`); the rest come in order.
    #[test]
    fn schedules_skip_times_out_of_range() {
        let secs = |list| {
            schedule(list)
                .iter()
                .map(|d| d.as_secs_f64())
                .collect::<Vec<_>>()
        };
        assert_eq!(secs("30, 5,x,-2,inf,NaN,1e20"), [0.0, 5.0, 30.0]);
        assert!(schedule("").is_empty());
    }
}
