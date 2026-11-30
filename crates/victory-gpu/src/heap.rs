//! The runtime's own heap: Windows' process heap, or mimalloc with
//! `VICTORY_ALLOCATOR=mimalloc`.
//!
//! A profile of another fork's submitting thread found about a quarter of its
//! samples in the Windows heap (list item B10): every list, map and vector of
//! ours is made and let go there, from many threads at once. mimalloc keeps
//! per-thread pages and frees without a global lock. On an RTX 5070 with
//! 31 GB it gave about 0.5 fps more and 2.5 ms less on the submitting thread,
//! but held 1.07 GB more private memory (1.1 GB with MIMALLOC_PURGE_DELAY=0
//! and MIMALLOC_ARENA_EAGER_COMMIT=0 too): the process heap stays the
//! default, and mimalloc is there to try on a PC with memory to spare.
//!
//! The choice is made once, at the first allocation of the process, from the
//! environment read without allocating (`GetEnvironmentVariableW` into a
//! buffer on the stack), so every block is freed by the allocator that made
//! it. Diagnostics builds count allocations around this one
//! (`copystat::Counting`); other builds use it directly.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// 0: not chosen yet; [`SYSTEM`] or [`MIMALLOC`].
static CHOICE: AtomicU8 = AtomicU8::new(0);
const SYSTEM: u8 = 1;
const MIMALLOC: u8 = 2;

/// Whether `VICTORY_ALLOCATOR` asks for mimalloc (`mimalloc`).
fn mimalloc_asked() -> bool {
    use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;
    const NAME: [u16; 18] = {
        let text = *b"VICTORY_ALLOCATOR\0";
        let mut wide = [0u16; 18];
        let mut i = 0;
        while i < text.len() {
            wide[i] = text[i] as u16;
            i += 1;
        }
        wide
    };
    let mut value = [0u16; 16];
    // SAFETY: a NUL-terminated name and a buffer of the size given.
    let n = unsafe { GetEnvironmentVariableW(NAME.as_ptr(), value.as_mut_ptr(), value.len() as u32) } as usize;
    n == 8 && value[..8].iter().zip(b"mimalloc").all(|(&w, &b)| w == u16::from(b) || w == u16::from(b.to_ascii_uppercase()))
}

fn choice() -> u8 {
    let c = CHOICE.load(Relaxed);
    if c != 0 {
        return c;
    }
    // Every thread that gets here first reads the same environment, so they
    // all come to the same choice.
    let c = if mimalloc_asked() { MIMALLOC } else { SYSTEM };
    let _ = CHOICE.compare_exchange(0, c, Relaxed, Relaxed);
    CHOICE.load(Relaxed)
}

/// The allocator in use, for the log.
pub(crate) fn name() -> &'static str {
    if choice() == SYSTEM { "the process heap" } else { "mimalloc (VICTORY_ALLOCATOR=mimalloc)" }
}

/// The allocator chosen for the process ([`choice`]).
pub(crate) struct Heap;

// SAFETY: every call goes to one allocator, the same for the whole process,
// with the caller's arguments unchanged.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { if choice() == SYSTEM { System.alloc(layout) } else { mimalloc::MiMalloc.alloc(layout) } }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { if choice() == SYSTEM { System.alloc_zeroed(layout) } else { mimalloc::MiMalloc.alloc_zeroed(layout) } }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on; the block was made by
        // the same allocator (the choice never changes).
        unsafe { if choice() == SYSTEM { System.dealloc(at, layout) } else { mimalloc::MiMalloc.dealloc(at, layout) } }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: as above.
        unsafe { if choice() == SYSTEM { System.realloc(at, layout, size) } else { mimalloc::MiMalloc.realloc(at, layout, size) } }
    }
}

/// Seconds between trims of the process heap (`VICTORY_HEAP_TRIM_S`, 0: none,
/// the default): the heap keeps the pages of blocks let go committed for
/// reuse, and after loading and long runs that is private memory no one
/// uses. `HeapSetInformation(HeapOptimizeResources)` gives the free pages
/// back (list item R5). It holds the heap's lock while it works, so every
/// thread that allocates meanwhile waits: the log says how long it took.
///
/// Whatever our own allocator ([`choice`]): with mimalloc ours are no longer
/// in the process heap, but the driver's, the D3D12 runtime's and the
/// title's (its C runtime's) still are; its segments grew from 2,132 to
/// 2,353 MB in a run with mimalloc, and the trim did not run then.
fn trim_seconds() -> u64 {
    std::env::var("VICTORY_HEAP_TRIM_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// The process's private bytes.
fn private_bytes() -> usize {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process, into a structure of the size given.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb) };
    counters.PrivateUsage
}

/// Starts the trimming thread once, if [`trim_seconds`] asks for one,
/// whichever allocator is ours.
pub(crate) fn start_trimming() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let seconds = trim_seconds();
    if seconds == 0 {
        return;
    }
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-heap-trim".into()).spawn(move || {
            /// `HEAP_OPTIMIZE_RESOURCES_INFORMATION`, version 1.
            #[repr(C)]
            struct Optimize {
                version: u32,
                flags: u32,
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(seconds));
                let before = private_bytes();
                let began = std::time::Instant::now();
                let info = Optimize { version: 1, flags: 0 };
                // SAFETY: the process heap, with the structure the class takes.
                let ok = unsafe {
                    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapOptimizeResources, HeapSetInformation};
                    HeapSetInformation(GetProcessHeap(), HeapOptimizeResources, (&raw const info).cast(), size_of::<Optimize>())
                } != 0;
                let ms = began.elapsed().as_secs_f64() * 1e3;
                let after = private_bytes();
                tracing::info!(
                    ok,
                    ms = format_args!("{ms:.1}"),
                    before_mb = before >> 20,
                    after_mb = after >> 20,
                    "the process heap's free pages given back (VICTORY_HEAP_TRIM_S)"
                );
            }
        });
    });
}

#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: Heap = Heap;

#[cfg(test)]
mod tests {
    /// Blocks of every size class come back usable and aligned.
    #[test]
    fn blocks_are_made_and_let_go() {
        for size in [1usize, 24, 4096, 70_000, 5 << 20] {
            let mut v = vec![0xabu8; size];
            v[size - 1] = 1;
            assert_eq!(v[size - 1], 1);
            assert!(v[..size - 1].iter().all(|&b| b == 0xab));
            let aligned = std::alloc::Layout::from_size_align(size, 64).unwrap();
            // SAFETY: a non-zero layout, freed with the same layout.
            unsafe {
                let at = std::alloc::alloc(aligned);
                assert!(!at.is_null() && (at as usize).is_multiple_of(64));
                std::alloc::dealloc(at, aligned);
            }
        }
        assert!(!super::name().is_empty());
    }
}
