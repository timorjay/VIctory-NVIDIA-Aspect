//! `xmem.dll`: console memory, served from host memory. The GPU side works
//! from CPU addresses (unified memory), so memory types and bandwidth
//! classes change nothing here; what constrains addresses (alignment,
//! 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;

/// Whether we run under Wine (its ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: LazyLock<bool> = LazyLock::new(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    });
    *WINE
}

/// The title's own memory, as far as the runtime sees it: pages of its
/// physical-page sections committed (each counted once, whichever view;
/// [`Section::committed`]), and private memory `XMemVirtualAlloc` committed
/// less what the title's `VirtualFree` let go (counted only with
/// `VICTORY_XMEM_USED=title`). For [`XMemGetWorkingSetStatistics`].
static TITLE_SECTION_BYTES: AtomicUsize = AtomicUsize::new(0);
static TITLE_PRIVATE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Sets a section page's committed bit; counts the page if it was not set.
fn mark_committed(word: &std::sync::atomic::AtomicU64, bit: u64) {
    if word.fetch_or(bit, Ordering::AcqRel) & bit == 0 {
        TITLE_SECTION_BYTES.fetch_add(PAGE, Ordering::Relaxed);
    }
}

/// Committed private bytes in `[address, address + size)`, or with `size`
/// 0 in the whole allocation `address` begins (as `MEM_RELEASE` frees it).
fn committed_private(address: usize, size: usize) -> usize {
    use windows_sys::Win32::System::Memory::MEM_PRIVATE;
    let end = if size == 0 { usize::MAX } else { address.saturating_add(size) };
    let (mut at, mut sum) = (address, 0usize);
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own process into a sized structure.
        let got = unsafe {
            VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if got == 0 || info.RegionSize == 0 || (size == 0 && info.AllocationBase as usize != address) {
            break;
        }
        let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            sum += region_end.min(end) - at.max(info.BaseAddress as usize);
        }
        at = region_end;
    }
    sum
}

/// Whether the title is told its own memory as what it uses
/// (`VICTORY_XMEM_USED=title`) rather than all the process has committed
/// (the default, as before).
fn xmem_used_title() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var("VICTORY_XMEM_USED").is_ok_and(|v| v.trim().eq_ignore_ascii_case("title")));
    *ON
}

/// Standard memory the title has handed to the system.
static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

// Console additions to the host's flags.
/// 2 MiB pages; the host reads this bit as large pages, which need a
/// privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`. Above them the console
/// adds GPU access bits (0x800-0x40000). Write-combining and uncached are
/// dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// The console's GPU access bits of a protection (`PAGE_GRAPHICS_NOACCESS`
/// 0x800, `_READONLY` 0x1000, `_READWRITE` 0x2000, `_EXECUTE` 0x4000,
/// `_EXECUTE_READ` 0x8000, `_EXECUTE_READWRITE` 0x10000), and of them those
/// that let it write.
const GPU_ACCESS: u32 = 0x1_f800;
const GPU_WRITES: u32 = 0x2000 | 0x1_0000;

/// Whether the console's protection `protect` has the GPU reach the memory
/// without writing it (another fork).
fn gpu_read_only(protect: u32) -> bool {
    protect & GPU_ACCESS != 0 && protect & GPU_WRITES == 0
}
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// The addresses XMem `flags` allow, first and last: the low 4 GiB for
/// 32-bit memory; else from 4 GiB (kept for 32-bit requests, which the
/// title's big pools would otherwise crowd out) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps
/// title memory there, and its ray-tracing structures must be (
/// the title's BVH builder refuses one above; the title asks for its GPU heap
/// with no field). Decision 0001.
fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    // Asked of addresses a view in our books alone shows
    // (`VICTORY_SOFT_VIEWS`): as if the view were mapped.
    if !base.is_null() {
        // After the GPU's page-mapping copies asked for before, which may
        // map over or from these addresses (`VICTORY_PAGE_MAP_ASIDE`).
        victory_gpu::queue::pages_aside_settled_over(&[(base as u64, (base as u64).saturating_add(size as u64))]);
        materialize_for(base as usize, size, Touch::TitleCall);
    }
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let asked = protect;
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later
    // (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: committing part of such a reservation later would fail
    // (the title's 23 calls never do); replace that part of the
    // placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one. (Its
            // protection is said all the same: the five parts of the title's
            // 32-bit graphics heap come this way. Write-combined parts are
            // not told `title_memory_protected` here: that would change
            // `VICTORY_WC_NO_BACK`'s regions, which wants an A/B of its own.)
            note_protection(asked, kind, flags, base as usize, size);
            // Its class of memory, for the guards' counts (plan item M2) and
            // the copy-back's (M5) by class in diagnostics builds, and
            // whether it is write-combined for `VICTORY_WC_PIECES` (off: then
            // nothing else changes). A part of the 32-bit graphics heap is
            // cached GPU-noncoherent (0x2004), one write-combined (0x2404).
            victory_gpu::title_memory_class(base as usize, size, asked);
            // Parts the GPU only reads (`VICTORY_GPU_READ_ONLY_NO_BACK`,
            // another fork).
            if gpu_read_only(asked) {
                victory_gpu::title_memory_gpu_read_only(base as usize, size);
            }
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // Address requirements apply to reservations at an address of our choice.
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        // The GPU side copies only the pages the title wrote since its last
        // copy (`victory_gpu`, decision 0007); placeholders cannot be
        // watched (their physical-page views are copied whole).
        if kind & MEM_RESERVE_PLACEHOLDER == 0 {
            kind |= MEM_WRITE_WATCH;
        }
    }
    let mut allocate = || {
        // SAFETY: the title's own arguments, cleaned of console bits; the
        // parameter points at `requirements`, which outlives the call.
        unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                base,
                size,
                kind,
                protect,
                if constrained {
                    &mut parameter
                } else {
                    std::ptr::null_mut()
                },
                constrained.into(),
            )
        }
    };
    // What of the range was committed before, to count only what this adds.
    // (Counted only when the title is to be told: the queries cost.)
    let counting = xmem_used_title() && kind & MEM_COMMIT != 0;
    let before = if counting && !base.is_null() { committed_private(base as usize, size) } else { 0 };
    let mut at = allocate();
    // The refusal's error, taken at once: what runs after may change the
    // thread's last error.
    let mut refused = at.is_null().then(std::io::Error::last_os_error);
    if kind & MEM_COMMIT != 0 && refused.as_ref().is_some_and(at_limit) && victory_gpu::free_spare_memory() > 0 {
        // At the commit limit: once more after the layer let go of what it
        // keeps only for reuse.
        at = allocate();
        if at.is_null() {
            refused = Some(std::io::Error::last_os_error());
        } else {
            refused = None;
            tracing::warn!(size, "title memory committed once the layer let go of its spare memory");
        }
    }
    if let Some(error) = refused {
        if kind & MEM_COMMIT != 0 {
            commit_refused(size, "virtual memory", error);
        } else {
            tracing::warn!(
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                %error,
                "XMemVirtualAlloc refused"
            );
        }
    }
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc"
        );
    }
    if !at.is_null() && !placeholder {
        victory_gpu::title_memory_allocated(at as usize, size);
    }
    if !at.is_null() && counting {
        let added = if base.is_null() { size.next_multiple_of(4096) } else { committed_private(at as usize, size).saturating_sub(before) };
        TITLE_PRIVATE_BYTES.fetch_add(added, Ordering::Relaxed);
    }
    // Views and holes only: the GPU side need not ask the kernel what was
    // written there (it would refuse).
    if !at.is_null() && placeholder {
        victory_gpu::title_memory_placeholder(at as usize, size);
        // One placeholder, known as such (`VICTORY_MAP_KEEP_SPLITS`).
        if keep_splits() && size.is_multiple_of(PAGE) {
            let mut physical = physical();
            if keeping(&mut physical) {
                physical.pieces.one(at as usize, size);
            }
        }
    }
    // The console's bits the host drops: write-combined memory is memory
    // the title's CPU writes and does not read (`VICTORY_WC_NO_BACK`).
    if !at.is_null() {
        victory_gpu::title_memory_protected(at as usize, size, asked, kind & MEM_RESERVE != 0);
    }
    note_protection(asked, kind, flags, at as usize, size);
    at
}

/// What the title asks its memory to be (the console's protection, with the
/// bits that say how each processor reaches it: 0x200 uncached, 0x400
/// write-combined, 0x800 and on the GPU's): said for the 1st, 2nd, 4th.. time of
/// each, with how much so far. (For placing it: memory the CPU reaches
/// uncached or write-combined is memory it does not read.)
fn note_protection(protect: u32, kind: u32, flags: u64, at: usize, size: usize) {
    type Seen = std::collections::HashMap<(u32, u32, u64), (u64, usize)>;
    static SEEN: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    let (n, bytes) = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let e = seen.get_or_insert_with(Default::default).entry((protect, kind, flags)).or_default();
        *e = (e.0 + 1, e.1 + size);
        *e
    };
    if n.is_power_of_two() {
        tracing::info!(
            "title memory asked for as protection {protect:#x}, kind {kind:#x}, flags {flags:#x}: {n} times, {} MB, last {at:#x}+{size:#x}",
            bytes >> 20
        );
    }
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag, since
// all of it is GPU-reachable here (the title's BVH builder, the
// only caller, wants graphics memory); remember the flags of
// `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // A view in our books alone (`VICTORY_SOFT_VIEWS`) is committed memory to
    // the title.
    materialize_for(address as usize, 1, Touch::TitleCall);
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header: the block's size and alignment, just below the
/// pointer handed out.
const HEADER: usize = 2 * size_of::<usize>();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    // An alignment of at least 16 leaves room for the header.
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

/// The allocation and free routines the title's exe exports as
/// `__XMemAllocationHooks__` (the title does): `XMemAlloc` and
/// `XMemFree` call them, for the title's own calls and its middleware's;
/// the `…Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        // Looked up once the title is mapped, which is before it runs.
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                // SAFETY: a mapped image and a NUL-terminated name.
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::info!(found = at != 0, "xmem allocation hooks");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (at as *const [usize; 2]).read() }
}

/// The title's general allocator, for middleware too: its hook if it has
/// one, else [`XMemAllocDefault`].
pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

/// See [`XMemAlloc`].
pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// The system allocator behind [`XMemAlloc`].
pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    // shortcut: the host heap's addresses lie above 2^40, unlike the
    // console's; nothing seen builds ray-tracing structures in this memory
    // (the title uses its GPU heap). Sub-allocate from a
    // reservation below 2^40 if one does.
    // SAFETY: the layout has a non-zero size.
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        tracing::warn!(size, "XMemAllocDefault: the host heap is out of memory");
        return block.cast();
    }
    // SAFETY: the block holds the alignment (at least the header) and then
    // `size` bytes.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user.cast()
    }
}

/// Frees what [`XMemAllocDefault`] returned, given the same attributes.
pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    // SAFETY: the address came from `XMemAlloc` with these attributes: a
    // whole reservation, or a header-prefixed block.
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            VirtualFree(address, 0, MEM_RELEASE);
            return;
        }
        let user = address.cast::<u8>();
        let [size, align] = user.sub(HEADER).cast::<[usize; 2]>().read();
        dealloc(
            user.sub(align),
            Layout::from_size_align_unchecked(size, align),
        );
    }
}

/// A retail console has no tools memory.
pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages: on the console, 64 KiB frames a title maps into its own
// reservations, at more than one address if it likes. Here each allocation
// is a pagefile-backed section, its pages are 64 KiB slices of it, and a
// mapping is a view of consecutive slices in place of a host placeholder.

const PAGE: usize = 64 << 10;

struct Section {
    handle: HANDLE,
    pages: usize,
    /// Made with `SEC_COMMIT` (a slab of `VICTORY_UMA_POOL`, or any section
    /// under Wine): every page is committed, nothing is to be asked.
    whole: bool,
    /// A view of the whole section, kept ([`Section::window`]); 0 if the
    /// host gave none.
    window: std::sync::OnceLock<usize>,
    /// A bit per page: committed, as far as [`Section::window`] asked.
    committed: Box<[std::sync::atomic::AtomicU64]>,
}

impl Section {
    /// Where bytes of `n` pages from page `index` on can be written,
    /// whether or not the pages are mapped anywhere, committed.
    ///
    /// Every DirectStorage write mapped a view of its pages, committed it,
    /// faulted each of its 4 KiB pages in and unmapped it again, all of it
    /// under the process's one address-space lock, with 24 workers, the
    /// title's own mapping calls (about 100,000 views of one page) and our
    /// guards asking for the same lock. One view of the section, kept,
    /// costs that once per page.
    /// `VICTORY_SECTION_WINDOW=0`: a view for each write, as before.
    fn window(&self, index: usize, n: usize) -> Option<usize> {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
        static ON: LazyLock<bool> =
            LazyLock::new(|| std::env::var_os("VICTORY_SECTION_WINDOW").is_none_or(|v| v != "0"));
        if !*ON || index + n > self.pages {
            return None;
        }
        let base = *self.window.get_or_init(|| {
            // SAFETY: the whole of a section we own.
            unsafe { MapViewOfFile(self.handle, FILE_MAP_WRITE, 0, 0, self.pages * PAGE) }.Value as usize
        });
        if base == 0 {
            return None;
        }
        if self.whole {
            return Some(base + index * PAGE);
        }
        let missing = |page: usize| self.committed[page / 64].load(Ordering::Acquire) >> (page % 64) & 1 == 0;
        let mut page = index;
        while page < index + n {
            if !missing(page) {
                page += 1;
                continue;
            }
            let run = (page..index + n).take_while(|&p| missing(p)).count();
            if run == 0 {
                continue; // another worker committed it meanwhile
            }
            if !commit(base + page * PAGE, run * PAGE) {
                return None;
            }
            for p in page..page + run {
                mark_committed(&self.committed[p / 64], 1 << (p % 64));
            }
            page += run;
        }
        Some(base + index * PAGE)
    }
}

impl Section {
    /// Commits the pages from `index` on that a view at `base` shows, unless
    /// all of them are ([`lean`]): committed for one view is for all.
    fn commit_shown(&self, index: usize, base: usize, len: usize) -> bool {
        use std::sync::atomic::Ordering;
        if self.whole {
            return true;
        }
        let pages = index..(index + len / PAGE).min(self.pages);
        let bit = |p: usize| (&self.committed[p / 64], 1 << (p % 64));
        let done = || {
            pages.clone().all(|p| {
                let (word, bit) = bit(p);
                word.load(Ordering::Acquire) & bit != 0
            })
        };
        if lean() && done() {
            return true;
        }
        if !counted(Call::Commit, || commit(base, len)) {
            return false;
        }
        for p in pages {
            let (word, bit) = bit(p);
            mark_committed(word, bit);
        }
        true
    }
}

// SAFETY: a section handle may be used from any thread.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        if let Some(&base) = self.window.get()
            && base != 0
        {
            // SAFETY: our view; whoever writes through it holds the section.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut c_void,
                })
            };
        }
        victory_gpu::title_memory_section_gone(self.handle as usize);
        let pages: u32 = self.committed.iter().map(|w| w.load(Ordering::Relaxed).count_ones()).sum();
        let _ = TITLE_SECTION_BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| {
            Some(b.saturating_sub(pages as usize * PAGE))
        });
        // SAFETY: our handle; views keep the section alive on their own.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Where a page lives, or what a view starts with: a section and a page
/// index in it.
#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

#[derive(Default)]
struct Physical {
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// Placeholders that are some view's own, left by its unmapping: address
    /// and length. The title may have joined one with others since.
    holes: HashMap<usize, usize>,
    /// Placeholders known exactly, the pieces of splits among them
    /// (`VICTORY_MAP_KEEP_SPLITS`; empty without it).
    pieces: Pieces,
}

impl Physical {
    /// What the page at `at` shows.
    fn slice_at(&self, at: usize) -> Option<Slice> {
        self.views
            .range(..=at)
            .next_back()
            .filter(|(base, (size, _))| at < *base + size)
            .map(|(base, (_, s))| Slice {
                index: s.index + (at - base) / PAGE,
                section: s.section.clone(),
            })
    }
}

/// How many placeholders [`Physical::pieces`] knows: none, and nothing is
/// asked of it (the title's `VirtualFree` takes no lock for it).
static PIECES_N: AtomicUsize = AtomicUsize::new(0);

/// Placeholders known to be exactly `[at, at + len)`, by address
/// (`VICTORY_MAP_KEEP_SPLITS`, [`keep_splits`]). With [`Physical::holes`]
/// alone, a placeholder is known only where a view's unmapping left one: the
/// rest of a placeholder a split cut a page out of, and the middle of a view
/// a page of which was unmapped (`unmap` maps the rest of it again on either
/// side), are not, and the next view there splits first, a call that fails
/// when the range is the whole placeholder. The pieces of every split are
/// kept here (and the title's own splits and joins, [`placeholders_changed`]),
/// so that a view mapped on one is mapped with no split. Forgetting is
/// always safe: what is not known is split first, as before.
#[derive(Default)]
struct Pieces(BTreeMap<usize, usize>);

impl Pieces {
    /// Whether `[at, at + len)` is known to be one placeholder.
    fn own(&self, at: usize, len: usize) -> bool {
        self.0.get(&at) == Some(&len)
    }

    /// The known placeholder that holds `[at, at + len)`, if any: address and
    /// length.
    fn holding(&self, at: usize, len: usize) -> Option<(usize, usize)> {
        let end = at.checked_add(len)?;
        self.0.range(..=at).next_back().filter(|&(&h, &n)| end <= h + n).map(|(&h, &n)| (h, n))
    }

    /// `[at, at + len)` is one placeholder now (a view's unmapping left it,
    /// a split cut it out, the title made or joined it): the known one that
    /// held it is cut in three, and nothing else known there stays.
    fn one(&mut self, at: usize, len: usize) {
        if len == 0 {
            return;
        }
        match self.holding(at, len) {
            Some((h, n)) => {
                self.0.remove(&h);
                if h < at {
                    self.0.insert(h, at - h);
                }
                if at + len < h + n {
                    self.0.insert(at + len, h + n - at - len);
                }
            }
            None => self.forget(at, len),
        }
        self.0.insert(at, len);
        PIECES_N.store(self.0.len(), Ordering::Relaxed);
    }

    /// Nothing is known of `[at, at + len)` any more (a view is there, or
    /// the title changed it).
    fn forget(&mut self, at: usize, len: usize) {
        let end = at.saturating_add(len.max(1));
        let hit: Vec<usize> = self.0.range(..end).rev().take_while(|&(&h, &n)| h + n > at).map(|(&h, _)| h).collect();
        for h in hit {
            self.0.remove(&h);
        }
        PIECES_N.store(self.0.len(), Ordering::Relaxed);
    }

    fn clear(&mut self) {
        self.0.clear();
        PIECES_N.store(0, Ordering::Relaxed);
    }
}

/// Adds `[at, at + len)` to `runs`, joined to the last one if it follows it.
fn push_run(runs: &mut Vec<(usize, usize)>, at: usize, len: usize) {
    match runs.last_mut() {
        Some((start, n)) if *start + *n == at => *n += len,
        _ => runs.push((at, len)),
    }
}

/// `ranges` in address order, those that touch or overlap as one.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (at, len) in ranges {
        match runs.last_mut() {
            Some((start, n)) if *start + *n >= at => *n = (*n).max(at + len - *start),
            _ => runs.push((at, len)),
        }
    }
    runs
}

/// The runs of pages `kept` leaves out, in order: first page and count.
fn gaps(kept: &[bool]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (k, &kept) in kept.iter().enumerate() {
        if kept {
            continue;
        }
        match out.last_mut() {
            Some((first, n)) if *first + *n == k => *n += 1,
            _ => out.push((k, 1)),
        }
    }
    out
}

/// The title's pages by number.
struct Pages {
    /// Where the next numbers are looked for: past every number given while
    /// they fit the title's 21 bits, then a cursor over the freed ones.
    next_page: usize,
    pages: HashMap<usize, Slice>,
}

/// The first page number given out; 0 stays unused.
const FIRST_PAGE: usize = 0x10_0000;
/// Numbers from here on do not survive the title's 21-bit `number >> 4`
/// ([`FRAMES`]).
const PAGE_LIMIT: usize = 1 << 25;

impl Pages {
    /// The first of `n` numbers, [`FRAMES`] apart, for new pages: after the
    /// last given while they fit the title's 21 bits (as before: nothing past
    /// `next_page` was given then), then the next run of `n` freed ones from
    /// where the last was found, once round. `None` if there is no such run.
    ///
    /// The title keeps a page's number as 21 bits of `number >> 4`; numbers
    /// went on growing, so a session that allocated 120 GiB of pages in all
    /// was given numbers the title cut short, which named other pages or
    /// none. From crossducking/RAZDA4A-XEN 06c48b53 (also in
    /// trustno1-coder/VIctory-NVIDIA), there the lowest free run; here the
    /// next one from a cursor, so no allocation sorts every number held under
    /// the lock DirectStorage's workers read.
    fn take(&mut self, n: usize) -> Option<usize> {
        let len = n.checked_mul(FRAMES).filter(|&len| len <= PAGE_LIMIT - FIRST_PAGE)?;
        let mut start = self.next_page.max(FIRST_PAGE);
        let mut wrapped = false;
        loop {
            if start + len > PAGE_LIMIT {
                if wrapped {
                    return None;
                }
                static REUSING: std::sync::Once = std::sync::Once::new();
                REUSING.call_once(|| tracing::info!("physical page numbers reach the title's 21 bits: freed ones given again"));
                (start, wrapped) = (FIRST_PAGE, true);
                continue;
            }
            // The last number of the run that is held, if one is.
            match (start..start + len).step_by(FRAMES).rev().find(|k| self.pages.contains_key(k)) {
                None => {
                    self.next_page = start + len;
                    return Some(start);
                }
                Some(held) => start = held + FRAMES,
            }
        }
    }
}

/// Where the title sees its pages: [`Physical::views`] the other way.
/// Locked apart from them, and only for a moment ([`PAGES`]).
#[derive(Default)]
struct Shown {
    /// The addresses that show a page, by the page's section and index.
    /// Views of more than [`SHORT`] pages are in `long`.
    pages: HashMap<(usize, usize), Vec<usize>>,
    /// Address, bytes, section, first page.
    long: Vec<(usize, usize, usize, usize)>,
}

/// Pages of a view noted page by page in [`Shown::pages`].
const SHORT: usize = 64;

/// Taken after [`PHYSICAL`] where both are.
static SHOWN: LazyLock<RwLock<Shown>> = LazyLock::new(Default::default);

fn shown_mut() -> RwLockWriteGuard<'static, Shown> {
    SHOWN.write().unwrap_or_else(|e| e.into_inner())
}

impl Shown {
    fn note(&mut self, base: usize, len: usize, slice: &Slice) {
        let section = Arc::as_ptr(&slice.section) as usize;
        if len / PAGE > SHORT {
            self.long.push((base, len, section, slice.index));
            return;
        }
        for k in 0..len / PAGE {
            self.pages.entry((section, slice.index + k)).or_default().push(base + k * PAGE);
        }
    }

    fn forget(&mut self, base: usize, len: usize, slice: &Slice) {
        if len / PAGE > SHORT {
            self.long.retain(|view| view.0 != base);
            return;
        }
        let section = Arc::as_ptr(&slice.section) as usize;
        for k in 0..len / PAGE {
            let key = (section, slice.index + k);
            if let Some(at) = self.pages.get_mut(&key) {
                at.retain(|&at| at != base + k * PAGE);
                if at.is_empty() {
                    self.pages.remove(&key);
                }
            }
        }
    }

    /// Where the title sees the page at `slice`: addresses and bytes.
    fn at(&self, slice: &Slice) -> Vec<(usize, usize)> {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut out: Vec<(usize, usize)> =
            self.pages.get(&(section, slice.index)).into_iter().flatten().map(|&at| (at, PAGE)).collect();
        for &(base, len, of, index) in &self.long {
            if of == section && (index..index + len / PAGE).contains(&slice.index) {
                out.push((base + (slice.index - index) * PAGE, PAGE));
            }
        }
        out
    }
}

/// See [`pages_written`].
pub(crate) fn stream_notice() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("VICTORY_STREAM_NOTICE").is_none_or(|v| v != "0"));
    *ON
}

/// The views, changed by the title's mapping calls; held for as long as
/// those take (the host maps, commits and unmaps under it).
static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(Default::default);

fn physical() -> MutexGuard<'static, Physical> {
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let physical = PHYSICAL.lock().unwrap_or_else(|e| e.into_inner());
    // (Within a mapping call of the title's: the wait counted, [`Timed`].)
    #[cfg(feature = "diagnostics")]
    TIMING.with(|t| {
        let (depth, waited) = t.get();
        if depth > 0 {
            t.set((depth, waited + began.elapsed().as_nanos() as u64));
        }
    });
    physical
}

/// The title's pages. Apart from the views: DirectStorage looks pages up at
/// every request, from 24 workers, and used to wait there for the title's
/// mapping calls (12,000 waits of 1 to 170 ms in a load of 90 s). Written
/// only where the title allocates or frees pages. Taken after [`PHYSICAL`]
/// where both are.
static PAGES: LazyLock<RwLock<Pages>> = LazyLock::new(|| {
    RwLock::new(Pages {
        // Page numbers are opaque to titles.
        next_page: FIRST_PAGE,
        pages: HashMap::new(),
    })
});

fn page_table() -> RwLockReadGuard<'static, Pages> {
    PAGES.read().unwrap_or_else(|e| e.into_inner())
}

fn page_table_mut() -> RwLockWriteGuard<'static, Pages> {
    PAGES.write().unwrap_or_else(|e| e.into_inner())
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    if n.checked_mul(PAGE).is_none_or(|size| size == 0) {
        return 0;
    }
    let Some(sections) = physical_sections(n, victory_gpu::uma_pool()) else {
        let error = std::io::Error::last_os_error();
        tracing::warn!(n, %error, "XMemAllocatePhysicalPages failed");
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
        return 0;
    };
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        sections = sections.len(),
        "XMemAllocatePhysicalPages"
    );
    let mut table = page_table_mut();
    let Some(first) = table.take(n) else {
        drop(table);
        // The title keeps 21 bits of a number ([`FRAMES`]). (The sections
        // go with `sections`.)
        tracing::warn!(n, "XMemAllocatePhysicalPages: out of page numbers");
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
        return 0;
    };
    // Page numbers go on from one section to the next: the title's pages
    // are consecutive numbers whatever sections hold them (a run of them
    // over two slabs is two views: `runs`, `XMemMapPhysicalPages`).
    let mut number = first;
    for section in &sections {
        for index in 0..section.pages {
            let slice = Slice {
                section: section.clone(),
                index,
            };
            table.pages.insert(number, slice);
            number += FRAMES;
        }
    }
    // Title memory is touched without our locks: a fault there may wait for
    // a mapping call, which takes them.
    drop(table);
    for index in 0..n {
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(first + index * FRAMES) };
    }
    1
}

/// The pages of a slab of `VICTORY_UMA_POOL`: 64 MiB, as in
/// stellarr-studio/kelvaroq patch 0063.
const SLAB: usize = 64 * MIB / PAGE;

/// Sections for `n` pages: one, reserved (committed under Wine), as before;
/// with `pool` ([`victory_gpu::uma_pool`]) slabs of [`SLAB`] pages, each
/// made committed while the GPU side's budget has room
/// (`VICTORY_UMA_POOL_COMMIT_MB`, [`victory_gpu::PoolCommit`]), else
/// reserved. `None` if the host refused a section (those made go again).
///
/// Why slabs, and committed: only a section made with `SEC_COMMIT` can be
/// opened as a heap of the card's (`OpenExistingHeapFromFileMapping`), and
/// the heap is the whole section: one section of the title's 6.1 GiB would
/// charge all of it to the memory the card shares at the first read.
/// Kelvaroq's probe on a card: a 64 MiB section opened in 4.1 ms and added
/// its full size to the working set. Committed, a section is charged to the
/// system commit from its making to its last owner's letting go, touched or
/// not; reserved (as before), its pages are committed when first mapped or
/// written (`commit`), since the title asks for 6.1 GiB at once, which a
/// busy host often cannot commit (error 1450).
fn physical_sections(n: usize, pool: bool) -> Option<Vec<Arc<Section>>> {
    let slab = if pool { SLAB } else { n };
    let mut sections = Vec::with_capacity(n.div_ceil(slab));
    let mut charged = 0;
    for first in (0..n).step_by(slab) {
        let pages = slab.min(n - first);
        let bytes = pages * PAGE;
        // Under Wine a committed section is a sparse file, free until
        // touched, and committing a reserved one page by page costs a
        // wineserver request each that scans every range committed so far:
        // commit it whole there, with no charge.
        let mut charge = (pool && !on_wine()).then(|| victory_gpu::PoolCommit::reserve(bytes as u64)).flatten();
        let mut whole = on_wine() || charge.is_some();
        let handle = section_of(bytes, whole).or_else(|| {
            // Refused committed (the commit limit): reserved, as before.
            drop(charge.take()?);
            whole = false;
            section_of(bytes, false)
        })?;
        if pool && !whole {
            victory_gpu::uma_pool_reserved_slab();
        }
        // For the GPU side's in-place census and openings: only a committed
        // section can be opened as a host heap.
        victory_gpu::title_memory_section(handle as usize, bytes as u64, whole);
        if let Some(charge) = charge {
            charge.attach(handle as usize);
            charged += bytes;
        }
        sections.push(Arc::new(Section {
            handle,
            pages,
            whole,
            window: std::sync::OnceLock::new(),
            committed: (0..pages.div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
        }));
    }
    if pool {
        tracing::info!(
            requested_mb = (n * PAGE) >> 20,
            committed_mb = charged >> 20,
            slabs = sections.len(),
            "VICTORY_UMA_POOL: physical pages in slabs"
        );
    }
    Some(sections)
}

/// A pagefile-backed section of `bytes`, committed whole or reserved.
fn section_of(bytes: usize, committed: bool) -> Option<HANDLE> {
    // SAFETY: plain section creation; the handle is the caller's.
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE | if committed { SEC_COMMIT } else { SEC_RESERVE },
            (bytes as u64 >> 32) as u32,
            bytes as u32,
            std::ptr::null(),
        )
    };
    (!handle.is_null()).then_some(handle)
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// Pages still mapped stay readable through their views until unmapped.
pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    // The GPU's page-mapping copies asked for before may map these pages
    // (`VICTORY_PAGE_MAP_ASIDE`): after them.
    victory_gpu::queue::pages_aside_settled();
    // SAFETY: the title passes `n` page numbers.
    let numbers = unsafe { std::slice::from_raw_parts(pages, n) }.to_vec();
    let mut table = page_table_mut();
    // Dropped without the lock: the last page of a section unmaps its window.
    let gone: Vec<Slice> = numbers.iter().filter_map(|number| table.pages.remove(number)).collect();
    drop(table);
    drop(gone);
    1
}

/// A view of our own on consecutive slices of one section, committed and
/// writable, unmapped when dropped.
struct View {
    at: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl View {
    /// Maps `n` slices from `slice` on.
    fn map(slice: &Slice, n: usize) -> Option<View> {
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
        let (offset, len) = ((slice.index * PAGE) as u64, n * PAGE);
        // SAFETY: slices of a section we own; the view is ours until dropped.
        let at = unsafe {
            MapViewOfFile(
                slice.section.handle,
                FILE_MAP_WRITE,
                (offset >> 32) as u32,
                offset as u32,
                len,
            )
        };
        if at.Value.is_null() {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not mapped for a write");
            return None;
        }
        let view = View { at, len };
        if !slice.section.whole && !commit(at.Value as usize, len) {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not committed for a write");
            return None;
        }
        Some(view)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view holds `len` committed read-write bytes, ours
        // alone while `self` lives (other views of the slices only alias
        // them, as the console's do).
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(self.at) };
    }
}

/// The pages behind bytes `[offset, offset + len)` of `pages` (64 KiB
/// each), as runs of consecutive slices of one section: each run's first
/// slice and its length in pages. One look at the page table. `None`
/// if a page is unknown or `pages` ends early.
fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    let table = page_table();
    let mut runs: Vec<(Slice, usize)> = Vec::new();
    for page in pages {
        let Some(slice) = table.pages.get(page) else {
            tracing::warn!(page, offset, len, "a physical page the title does not own (any more)");
            return None;
        };
        match runs.last_mut() {
            Some((first, n))
                if Arc::ptr_eq(&first.section, &slice.section)
                    && slice.index == first.index + *n =>
            {
                *n += 1;
            }
            _ => runs.push((slice.clone(), 1)),
        }
    }
    Some(runs)
}

/// Whether the title owns every page under bytes `[offset, offset + len)`.
pub(crate) fn pages_known(pages: &[usize], offset: usize, len: usize) -> bool {
    let table = page_table();
    pages
        .get(offset / PAGE..(offset + len).div_ceil(PAGE))
        .is_some_and(|pages| pages.iter().all(|page| table.pages.contains_key(page)))
}

/// Where the title sees the pages under bytes `[offset, offset + len)` now,
/// in order (for the streaming trace: whether that changed while a request
/// wrote them).
pub(crate) fn pages_shown(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let numbers = pages.get(offset / PAGE..(offset + len).div_ceil(PAGE)).unwrap_or_default();
    let slices: Vec<Slice> = {
        let table = page_table();
        numbers.iter().filter_map(|n| table.pages.get(n)).cloned().collect()
    };
    let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
    let mut at: Vec<(usize, usize)> = slices.iter().flat_map(|slice| shown.at(slice)).collect();
    at.sort_unstable();
    at
}

/// Copies `data` into physical pages, from `offset` bytes into the first,
/// whether or not they are mapped anywhere (DirectStorage destinations).
/// One view per run of consecutive pages, not one per page: each view
/// costs a map, a commit and an unmap (which flushes every core's TLB).
/// False if a page is unknown or the host fails.
pub(crate) fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let (mut within, mut done) = (offset % PAGE, 0);
    for (slice, n) in &runs {
        let k = (n * PAGE - within).min(data.len() - done);
        if let Some(at) = slice.section.window(slice.index, *n) {
            // SAFETY: committed bytes of the section's view, which `runs`
            // holds; the title's other uses of them race as on the console.
            unsafe { std::ptr::copy_nonoverlapping(data[done..].as_ptr(), (at + within) as *mut u8, k) };
        } else {
            let Some(mut view) = View::map(slice, *n) else {
                return false;
            };
            view.bytes()[within..within + k].copy_from_slice(&data[done..done + k]);
        }
        (within, done) = (0, done + k);
    }
    true
}

/// Bytes `[offset, offset + len)` of physical pages, writable in place
/// until dropped: DirectStorage decodes into it instead of a buffer it
/// would then copy.
pub(crate) struct PageWindow {
    view: Window,
    within: usize,
    len: usize,
}

enum Window {
    /// In the section's own view, which the section holds.
    Kept(usize, #[expect(dead_code, reason = "held for the view")] Arc<Section>),
    Own(View),
}

impl PageWindow {
    pub(crate) fn bytes(&mut self) -> &mut [u8] {
        let (within, len) = (self.within, self.len);
        match &mut self.view {
            // SAFETY: committed bytes of the section's view, ours alone as
            // far as the runtime goes (other views alias them, as the
            // console's do).
            Window::Kept(at, _) => unsafe { std::slice::from_raw_parts_mut((*at + within) as *mut u8, len) },
            Window::Own(view) => &mut view.bytes()[within..within + len],
        }
    }
}

/// A window on bytes `[offset, offset + len)` of `pages` when they are
/// consecutive pages of one allocation (how titles usually hand them out);
/// `None` otherwise (pages of several allocations, out of order, or
/// unknown, or a host failure), which `write_physical` then handles or
/// reports.
pub(crate) fn page_window(pages: &[usize], offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(pages, offset, len)?;
    let [(slice, n)] = runs.as_slice() else {
        return None;
    };
    let view = match slice.section.window(slice.index, *n) {
        Some(at) => Window::Kept(at, slice.section.clone()),
        None => Window::Own(View::map(slice, *n)?),
    };
    Some(PageWindow {
        view,
        within: offset % PAGE,
        len,
    })
}

/// The title addresses that show bytes `[offset, offset + len)` of `pages`
/// now, byte for byte, as runs (address, bytes) in address order: a write
/// to the pages through a view of our own ([`page_window`],
/// [`write_physical`]) lands there too, and nothing that watches those
/// addresses sees it. Empty if no view shows them. Byte for byte, not by
/// whole pages: the title packs several small textures into one page and
/// fills each with a request of its own.
pub(crate) fn shown_at(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        touched.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    {
        let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
        for (i, slice) in slices.iter().enumerate() {
            let Some(slice) = slice else { continue };
            // The bytes of this page that the write covers.
            let lo = if i == 0 { offset % PAGE } else { 0 };
            let hi = (end - (first + i) * PAGE).min(PAGE);
            pieces.extend(shown.at(slice).into_iter().map(|(at, _)| (at + lo, hi - lo)));
        }
    }
    pieces.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, bytes) in pieces {
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += bytes,
            _ => runs.push((at, bytes)),
        }
    }
    runs
}

/// DirectStorage has put bytes `[offset, offset + len)` of `pages` into
/// memory, through a view of our own: the GPU side is told where the title
/// sees them, so that what it copied there before they arrived (a texture
/// uploaded when its view was written holds whatever the pages held then)
/// is copied again. Call when the bytes are there.
/// `VICTORY_STREAM_NOTICE=0`: not told; what is then done is
/// `VICTORY_PAGE_WRITES`' to say (`victory_gpu::title_memory_written`).
pub(crate) fn pages_written(pages: &[usize], offset: usize, len: usize) {
    if len == 0 {
        return;
    }
    for (at, bytes) in shown_at(pages, offset, len) {
        if stream_notice() {
            victory_gpu::kernel_will_write(at, bytes);
        } else {
            victory_gpu::title_memory_written(at, bytes, true);
        }
    }
}

/// What the title's mapping calls cost since the last asking, for the
/// streaming log, counted only while that log is on: calls, pages,
/// milliseconds in all, the longest one's and waiting for the lock; the same
/// of the GPU's page-mapping copies ([`map_alias`]; calls and milliseconds);
/// and by system call (unmap, split, map, commit) how many and their
/// milliseconds.
static MAPPING: [std::sync::atomic::AtomicU64; 15] = [const { std::sync::atomic::AtomicU64::new(0) }; 15];

pub(crate) fn map_costs() -> Option<String> {
    let n: [u64; 15] = std::array::from_fn(|i| MAPPING[i].swap(0, Ordering::Relaxed));
    let time = |i: usize| matches!(i, 2 | 3 | 4 | 6 | 8 | 10 | 12 | 14);
    (n[0] + n[5] > 0).then(|| {
        let all: Vec<String> = n
            .iter()
            .enumerate()
            .map(|(i, &n)| if time(i) { n / 1_000_000 } else { n })
            .map(|n| n.to_string())
            .collect();
        all.join("\t")
    })
}

/// The system calls that change a mapping, as [`MAPPING`] counts them.
#[derive(Clone, Copy)]
enum Call {
    Unmap = 7,
    Split = 9,
    Map = 11,
    Commit = 13,
}

/// Runs `f`, a system call, and counts it while the streaming log is on.
fn counted<T>(call: Call, f: impl FnOnce() -> T) -> T {
    tally(
        match call {
            Call::Unmap => Kernel::Unmap,
            Call::Split => Kernel::Split,
            Call::Map => Kernel::Map,
            Call::Commit => Kernel::Commit,
        },
        false,
        1,
    );
    if !super::dstorage::stream_log::on() {
        return f();
    }
    let started = std::time::Instant::now();
    let done = f();
    MAPPING[call as usize].fetch_add(1, Ordering::Relaxed);
    MAPPING[call as usize + 1].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    done
}

/// Counts a mapping call when dropped.
struct Costed {
    started: std::time::Instant,
    /// `None`: a copy of mappings.
    pages: Option<usize>,
    waited: u64,
}

impl Costed {
    fn begin(pages: Option<usize>) -> Option<Costed> {
        super::dstorage::stream_log::on().then(|| Costed { started: std::time::Instant::now(), pages, waited: 0 })
    }
}

impl Drop for Costed {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let Some(pages) = self.pages else {
            MAPPING[5].fetch_add(1, Ordering::Relaxed);
            MAPPING[6].fetch_add(ns, Ordering::Relaxed);
            return;
        };
        for (i, n) in [1, pages as u64, ns].into_iter().enumerate() {
            MAPPING[i].fetch_add(n, Ordering::Relaxed);
        }
        MAPPING[3].fetch_max(ns, Ordering::Relaxed);
        MAPPING[4].fetch_add(self.waited, Ordering::Relaxed);
    }
}

/// Whether a mapping change asks the host only for what it needs: no split
/// of a placeholder that is already the view's own, no commit of section
/// pages that are committed (`VICTORY_MAP_LEAN=0`: both every time, as
/// before).
///
/// All of the title's streaming goes through one thread, which maps the
/// pages of a batch and then submits it. Each call waits for the process's
/// one address-space lock, behind the guards' and the driver's: 200 to 400
/// us a page in the world against 10 in a menu, 2 to 4 s of every 5 s of
/// that thread (runs stream-1 and -2; all six stacks taken of it in the
/// opening were in these calls), so that models came as fast as their pages
/// could be mapped. A page took up to four calls (unmap, split, map,
/// commit), twice: the title maps a page into its pool and then has the GPU
/// map it into its tiled heap.
fn lean() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_MAP_LEAN").is_none_or(|v| v != "0"));
    *ON
}

// The title's mapping calls with fewer calls of the host's (package BB of the
// CPU work, round 6). Each switch is off unless asked for, and `VICTORY_AB`
// can flip it while the title runs; a call reads each once. Counted in the
// frame-rate line (`victory_gpu::mapcalls`): kernel calls made and left out,
// and the time on the title's threads. Why: these calls run on the title's
// own threads (its streaming thread, and `CopyPageMappingsBatchX` on the
// thread that submits), each kernel call waiting for the process's one
// address-space lock, which our guards' protection changes take too: 45 us a
// map and 93 us an unmap upstream (trustno1-coder/VIctory-NVIDIA, fb838e82's
// notes), 445,503 maps and 349,175 unmaps in 143 s of a streaming run, and
// one page-mapping copy 467 ms of a frame of 608.

/// Where the title maps the same pages at the same address again (the pages a
/// view of the host's shows there now, exactly), the view is kept: no unmap,
/// no map (`VICTORY_MAP_SAME_SKIP`). The GPU side is told as of a view
/// unmapped and mapped anew (`victory_gpu::title_memory_kept`, then
/// `title_memory_remapped` and `title_memory_view`), in the same order, and
/// what its guards made read-only of the view is made read-write, as a new
/// view is: what is noted of the memory (guards, write stamps, hot pages,
/// texture slots, in-place views, the card's merges) goes as before, and it is
/// taken for written at the next asking. Not kept: a view in the books alone
/// (`VICTORY_SOFT_VIEWS`, no host calls anyway), or a call whose pages are
/// not all shown so (it goes the usual way). shortcut: a protection the title
/// set on the view itself (`VirtualProtect`, not seen here) stays, where a new
/// view would be read-write. To check in the title: the frame line's views
/// kept, and `VICTORY_REFRESH_CHECK=1` and captures as the world streams.
fn same_skip() -> bool {
    forced(1, crate::fast::asked!("VICTORY_MAP_SAME_SKIP"))
}

/// The placeholders of splits are kept in the books ([`Pieces`]), so that a
/// view mapped on one is mapped with no split before it
/// (`VICTORY_MAP_KEEP_SPLITS`; with [`lean`]). The books start empty when it
/// is turned on, and are let go when it is turned off ([`keeping`]).
fn keep_splits() -> bool {
    forced(2, crate::fast::asked!("VICTORY_MAP_KEEP_SPLITS"))
}

/// A split that cut a range out is taken for its being one placeholder, with
/// no `VirtualQuery` to ask (`VICTORY_MAP_LOOKUPS`; [`map_lazy`], views in the
/// books alone). A split succeeds only inside one placeholder, and leaves the
/// range one of its own.
fn lookups() -> bool {
    forced(4, crate::fast::asked!("VICTORY_MAP_LOOKUPS"))
}

/// The GPU side is told of a call's views once a stretch of them that touch,
/// not once a view or a page, and the page-mapping copies of one
/// `CopyPageMappingsBatchX` that go one after the other are made under one
/// taking of the views' lock and one change of mapping for each [`GROUP`]
/// pages, not one per range (`VICTORY_MAP_BATCH`). Each notice is about a
/// range, so one about two that touch does what the two did; a view's notice
/// still comes before its host call, and the views' own notices
/// (`title_memory_view`) after the range's.
fn batched() -> bool {
    forced(8, crate::fast::asked!("VICTORY_MAP_BATCH"))
}

#[cfg(test)]
thread_local! {
    /// Tests: the switches turned on for this thread alone (bits as
    /// [`forced`] takes them).
    static FORCED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// A switch, or on for the tests that ask for it on their thread.
fn forced(bit: u8, on: bool) -> bool {
    #[cfg(test)]
    if FORCED.get() & bit != 0 {
        return true;
    }
    let _ = bit;
    on
}

/// [`keep_splits`], and its books let go while it is off.
fn keeping(physical: &mut Physical) -> bool {
    let on = keep_splits();
    // (Tests turn it on for their own thread alone: the others leave it.)
    if !on && !cfg!(test) && PIECES_N.load(Ordering::Relaxed) != 0 {
        physical.pieces.clear();
    }
    on
}

/// The kernel calls counted for the frame line.
#[derive(Clone, Copy)]
enum Kernel {
    Unmap,
    Split,
    Map,
    Commit,
    Query,
    Protect,
}

/// `n` kernel calls of `kind` made (or, `avoided`, left out), for the frame
/// line; nothing without diagnostics.
#[inline(always)]
fn tally(kind: Kernel, avoided: bool, n: u64) {
    #[cfg(test)]
    TALLY.with(|t| {
        let mut all = t.get();
        all[kind as usize + if avoided { 6 } else { 0 }] += n;
        t.set(all);
    });
    #[cfg(feature = "diagnostics")]
    {
        use victory_gpu::mapcalls::{self, Kernel as K};
        let kind = match kind {
            Kernel::Unmap => K::Unmap,
            Kernel::Split => K::Split,
            Kernel::Map => K::Map,
            Kernel::Commit => K::Commit,
            Kernel::Query => K::Query,
            Kernel::Protect => K::Protect,
        };
        if avoided { mapcalls::avoided(kind, n) } else { mapcalls::made(kind, n) }
    }
    #[cfg(not(any(test, feature = "diagnostics")))]
    let _ = (kind, avoided, n);
}

#[cfg(test)]
thread_local! {
    /// Tests: [`tally`] on this thread, made then left out, by [`Kernel`].
    static TALLY: std::cell::Cell<[u64; 12]> = const { std::cell::Cell::new([0; 12]) };
}

/// A batch saved `locks` takings of the views' lock and `notices` notices to
/// the GPU side (diagnostics).
#[inline(always)]
fn saved(locks: usize, notices: usize) {
    #[cfg(feature = "diagnostics")]
    victory_gpu::mapcalls::saved(locks as u64, notices as u64);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (locks, notices);
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// Of the title's mapping calls on this thread: how deep in them, and the
    /// nanoseconds the outermost waited for the views' lock so far.
    static TIMING: std::cell::Cell<(u32, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// One of the title's mapping calls, timed for the frame line if it is the
/// outermost on its thread (diagnostics; nothing without).
struct Timed {
    /// When the outermost began, and its pages.
    #[cfg(feature = "diagnostics")]
    began: Option<(std::time::Instant, usize)>,
}

impl Timed {
    fn begin(pages: usize) -> Timed {
        #[cfg(feature = "diagnostics")]
        {
            let outermost = TIMING.with(|t| {
                let (depth, waited) = t.get();
                t.set((depth + 1, if depth == 0 { 0 } else { waited }));
                depth == 0
            });
            if outermost {
                let bits = [same_skip(), keep_splits(), lookups(), batched()]
                    .iter()
                    .enumerate()
                    .fold(0u8, |bits, (i, &on)| bits | (u8::from(on) << i));
                victory_gpu::mapcalls::switches(bits);
            }
            Timed { began: outermost.then(|| (std::time::Instant::now(), pages)) }
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            let _ = pages;
            Timed {}
        }
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    fn drop(&mut self) {
        let waited = TIMING.with(|t| {
            let (depth, waited) = t.get();
            t.set((depth.saturating_sub(1), waited));
            waited
        });
        if let Some((began, pages)) = self.began {
            victory_gpu::mapcalls::title_call(pages as u64, began.elapsed().as_nanos() as u64, waited);
        }
    }
}

/// What the GPU side is told of the views a call maps (as [`map`] tells it):
/// at once, or, gathered (`VICTORY_MAP_BATCH`), when dropped, the ranges that
/// touch as one and then each view.
struct Told {
    gather: bool,
    remapped: Vec<(usize, usize)>,
    /// Address, bytes, section, offset.
    views: Vec<(usize, usize, usize, u64)>,
}

impl Told {
    fn new(gather: bool) -> Told {
        Told { gather, remapped: Vec::new(), views: Vec::new() }
    }

    /// `[at, at + len)` shows `slice` and the slices after it from now on.
    fn mapped(&mut self, at: usize, len: usize, slice: &Slice) {
        let (section, offset) = (slice.section.handle as usize, (slice.index * PAGE) as u64);
        if !self.gather {
            // New contents, read-write: the GPU side's copies no longer guard it.
            victory_gpu::title_memory_remapped(at, len);
            // What the range shows now, for the GPU side's in-place census.
            victory_gpu::title_memory_view(at, len, section, offset);
            return;
        }
        self.remapped.push((at, len));
        self.views.push((at, len, section, offset));
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        if self.remapped.is_empty() {
            return;
        }
        let asked = self.remapped.len();
        let runs = merged(std::mem::take(&mut self.remapped));
        for &(at, len) in &runs {
            victory_gpu::title_memory_remapped(at, len);
        }
        // After the ranges' notices, which forget what views were there.
        for &(at, len, section, offset) in &self.views {
            victory_gpu::title_memory_view(at, len, section, offset);
        }
        saved(0, asked - runs.len());
    }
}

/// Whether the view at `at` is one in the books alone ([`soft_views`]).
fn in_books_alone(at: usize) -> bool {
    LAZY_N.load(Ordering::Acquire) != 0 && lazy_read().contains_key(&at)
}

/// Whether the host's view at `base` is exactly `len` bytes and shows
/// `slice` and the slices after it ([`same_skip`]).
fn same_view(physical: &Physical, base: usize, len: usize, slice: &Slice) -> bool {
    physical
        .views
        .get(&base)
        .is_some_and(|(n, s)| *n == len && Arc::ptr_eq(&s.section, &slice.section) && s.index == slice.index)
        && !in_books_alone(base)
}

/// The views a call is to map from `base` on, one per run of consecutive
/// slices of one section (as [`XMemMapPhysicalPages`] makes them): address,
/// bytes and first slice, if the host's views there show each already
/// ([`same_view`]); else `None` (a page unknown too).
fn same_runs(physical: &Physical, base: usize, slices: &[Option<Slice>]) -> Option<Vec<(usize, usize, Slice)>> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < slices.len() {
        let first = slices[i].clone()?;
        let run = 1 + slices[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(slice, k)| slice.as_ref().is_some_and(|s| Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k))
            .count();
        let (at, len) = (base + i * PAGE, run * PAGE);
        if !same_view(physical, at, len, &first) {
            return None;
        }
        runs.push((at, len, first));
        i += run;
    }
    (!runs.is_empty()).then_some(runs)
}

/// Keeps the host's views `runs` (address, bytes, what they show) as they
/// are ([`same_skip`]): the GPU side is told as `unmap` and `map` tell it,
/// all the unmappings first. The views, holes and pages shown stay as they
/// are, which is what the unmap and the map would have left.
fn keep_runs(runs: &[(usize, usize, Slice)], batch: bool) {
    let ranges: Vec<(usize, usize)> = runs.iter().map(|r| (r.0, r.1)).collect();
    let told = if batch { merged(ranges.clone()) } else { ranges };
    let opened: usize = told.iter().map(|&(at, len)| victory_gpu::title_memory_kept(at, len)).sum();
    tally(Kernel::Protect, false, opened as u64);
    tally(Kernel::Unmap, true, runs.len() as u64);
    tally(Kernel::Map, true, runs.len() as u64);
    saved(0, runs.len() - told.len());
    let mut told = Told::new(batch);
    for (at, len, slice) in runs {
        told.mapped(*at, *len, slice);
    }
}

/// Whether the placeholder at `base` is `len` long, as [`show`] takes `own`
/// (a hole left by an unmapping, with [`lean`]); and whether that came of
/// [`Pieces`] alone, a split left out ([`keep_splits`]). A known placeholder
/// that holds the range has it cut out here, so that [`show`] maps at once.
fn own_placeholder(physical: &mut Physical, base: usize, len: usize) -> (bool, bool) {
    let held = physical.holes.remove(&base) == Some(len) && lean();
    if held || !lean() || !keeping(physical) {
        return (held, false);
    }
    if physical.pieces.own(base, len) {
        return (true, true);
    }
    if let Some((h, n)) = physical.pieces.holding(base, len) {
        if split(base, len) {
            physical.pieces.one(base, len);
        } else {
            // Not what the books said: the range may be the whole placeholder
            // (then the map below does), or not (then [`show`] splits).
            physical.pieces.forget(h, n);
        }
        return (true, false);
    }
    (false, false)
}

/// The title's streaming thread runs below normal priority, as do sixteen
/// workers of ours when pipelines are made; on the console nothing else
/// wants its core. Called where that thread maps and submits: lifts a
/// thread that is below normal to above it (`VICTORY_STREAM_PRIORITY=0`:
/// left as the title set it).
pub(crate) fn lift_thread() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("VICTORY_STREAM_PRIORITY").is_none_or(|v| v != "0"));
    if !*ON {
        return;
    }
    // From idle up: with `VICTORY_TITLE_PRIORITIES=0` (the launchers' setting)
    // the streaming thread keeps the title's idle (-15), not "below normal".
    // The failure value, THREAD_PRIORITY_ERROR_RETURN, is positive.
    // SAFETY: plain calls on this thread.
    unsafe {
        let thread = GetCurrentThread();
        if matches!(GetThreadPriority(thread), -15..0) {
            SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    // Read before any lock is taken: a fault in title memory may wait for
    // the mapping call that holds them.
    // SAFETY: the title passes `n` page numbers, or null.
    let pages = (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    // The GPU's page-mapping copies asked for before may map over or from
    // these addresses (`VICTORY_PAGE_MAP_ASIDE`): after them, before any lock.
    victory_gpu::queue::pages_aside_settled_over(&[(base as u64, base.saturating_add(n.saturating_mul(PAGE)) as u64)]);
    let _timed = Timed::begin(n);
    let mut costed = Costed::begin(Some(n));
    let _called = victory_gpu::timeline::span("the title's XMemMapPhysicalPages");
    let _busy = Busy::begin();
    let mut physical = physical();
    if let Some(costed) = &mut costed {
        costed.waited = costed.started.elapsed().as_nanos() as u64;
    }
    // Until the pages are mapped again: `unmap` takes whole views away and
    // maps what stays of them again, and a mapped view is a reservation
    // until it is committed. A read of title memory in place must not fall
    // into that gap (`victory_gpu::title_memory_remapping`).
    let _changing = victory_gpu::title_memory_remapping_in(|| remapping_extent(&physical, base, n.checked_mul(PAGE)?));
    let batch = batched();
    // The same pages at the same address: the views stay ([`same_skip`]).
    let mut found = None;
    if let Some(pages) = &pages
        && same_skip()
    {
        let slices = lookup_pages(pages);
        if let Some(runs) = same_runs(&physical, base, &slices) {
            keep_runs(&runs, batch);
            return address;
        }
        found = Some(slices);
    }
    unmap(&mut physical, base, n * PAGE);
    let Some(pages) = pages else {
        return address;
    };
    let slices: Vec<Option<Slice>> = found.unwrap_or_else(|| lookup_pages(&pages));
    // (Dropped, and so told, on every way out below.)
    let mut told = Told::new(batch);
    let mut i = 0;
    while i < n {
        let Some(first) = slices[i].clone() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + slices[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(slice, k)| {
                slice.as_ref().is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if !map_told(&mut physical, base + i * PAGE, run * PAGE, first, &mut told) {
            return std::ptr::null_mut();
        }
        i += run;
    }
    address
}

/// What the title's pages `pages` are, one look at the page table.
fn lookup_pages(pages: &[usize]) -> Vec<Option<Slice>> {
    let table = page_table();
    pages.iter().map(|page| table.pages.get(page).cloned()).collect()
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    lift_thread();
    let _doing = crate::title_pump::doing(crate::title_pump::Doing::Scatter);
    let _timed = Timed::begin(n);
    // With [`batched`], also by the caller alone: a group of pages under one
    // taking of the lock, not one each.
    if (side_by_side() > 1 || batched()) && n > 1 {
        // Read before any lock is taken, as in `XMemMapPhysicalPages`.
        let wanted: Vec<(usize, usize)> = (0..n)
            // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
            .map(|i| unsafe { (*addresses.add(i) as usize, if pages.is_null() { 0 } else { *pages.add(i) }) })
            .collect();
        if wanted.iter().all(|w| w.0 % PAGE == 0) {
            // As in `XMemMapPhysicalPages` (which the calls below go through).
            let spans: Vec<(u64, u64)> = wanted.iter().map(|w| (w.0 as u64, w.0.saturating_add(PAGE) as u64)).collect();
            victory_gpu::queue::pages_aside_settled_over(&spans);
            return scatter(&wanted).into();
        }
    }
    for i in 0..n {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (address, page) = unsafe {
            (
                *addresses.add(i),
                if pages.is_null() || *pages.add(i) == 0 {
                    std::ptr::null()
                } else {
                    pages.add(i)
                },
            )
        };
        if XMemMapPhysicalPages(address, 1, page).is_null() {
            return 0;
        }
    }
    1
}

/// Maps the physical pages shown at `[from, from + len)` at `to` as well,
/// in place of what `to` shows; `from` 0 unmaps. The GPU's page-mapping
/// copies (`victory_gpu`, queue `CopyPageMappingsBatchX`):
/// the title maps pages into a pool view, then has the GPU map them into its tiled
/// heap. Page by page; false if a source page is not mapped physical memory.
pub fn map_alias(to: u64, from: u64, len: u64) -> bool {
    alias_as(to, from, len, soft_views())
}

/// [`map_alias`]; `lazy`: the views are kept in the books alone
/// ([`soft_views`]).
fn alias_as(to: u64, from: u64, len: u64, lazy: bool) -> bool {
    let (to, from, len) = (to as usize, from as usize, len as usize);
    let _timed = Timed::begin(len / PAGE);
    let _costed = Costed::begin(None);
    let _busy = Busy::begin();
    let mut physical = physical();
    // As in `XMemMapPhysicalPages`: no read in place meets the gap.
    let _changing = victory_gpu::title_memory_remapping_in(|| remapping_extent(&physical, to, len));
    alias_in(&mut physical, to, from, len, lazy)
}

/// [`alias_as`], with [`PHYSICAL`] and the change of mapping held.
fn alias_in(physical: &mut Physical, to: usize, from: usize, len: usize, lazy: bool) -> bool {
    let batch = batched();
    if from != 0
        && same_skip()
        && let Some(done) = alias_kept(physical, to, from, len, lazy, batch)
    {
        return done;
    }
    unmap(physical, to, len);
    let mut told = Told::new(batch);
    for k in (0..len).step_by(PAGE) {
        if from == 0 {
            break;
        }
        let at = from + k;
        let Some(slice) = physical.slice_at(at) else {
            return false;
        };
        let mapped = if lazy {
            map_lazy_told(physical, to + k, PAGE, slice, &mut told)
        } else {
            map_told(physical, to + k, PAGE, slice, &mut told)
        };
        if !mapped {
            return false;
        }
    }
    true
}

/// [`alias_in`] where some pages at `to` show already what they are to show,
/// each a view of the host's of that page alone ([`same_skip`]): those are
/// kept, and the others unmapped (a stretch at a time, as the whole range
/// was) and mapped as before. `None`, and the usual way, which answers the
/// same: none is kept, the ranges overlap or are off the page grid, or a page
/// at `from` is not mapped.
fn alias_kept(physical: &mut Physical, to: usize, from: usize, len: usize, lazy: bool, batch: bool) -> Option<bool> {
    let n = len / PAGE;
    if n == 0 || !(to | from | len).is_multiple_of(PAGE) || (to < from.checked_add(len)? && from < to.checked_add(len)?) {
        return None;
    }
    let slices: Vec<Slice> = (0..n).map(|k| physical.slice_at(from + k * PAGE)).collect::<Option<_>>()?;
    let kept: Vec<bool> = slices.iter().enumerate().map(|(k, slice)| same_view(physical, to + k * PAGE, PAGE, slice)).collect();
    let n_kept = kept.iter().filter(|&&k| k).count();
    if n_kept == 0 {
        return None;
    }
    // Told as unmapped first, as `unmap` of the whole range tells it; the
    // rest unmapped, which leaves what is at `from` as it was (no overlap).
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (k, _) in kept.iter().enumerate().filter(|&(_, &kept)| kept) {
        if batch {
            push_run(&mut runs, to + k * PAGE, PAGE);
        } else {
            runs.push((to + k * PAGE, PAGE));
        }
    }
    let opened: usize = runs.iter().map(|&(at, len)| victory_gpu::title_memory_kept(at, len)).sum();
    tally(Kernel::Protect, false, opened as u64);
    tally(Kernel::Unmap, true, n_kept as u64);
    tally(Kernel::Map, true, n_kept as u64);
    saved(0, n_kept - runs.len());
    for (first, count) in gaps(&kept) {
        unmap(physical, to + first * PAGE, count * PAGE);
    }
    let mut told = Told::new(batch);
    for (k, slice) in slices.into_iter().enumerate() {
        let at = to + k * PAGE;
        if kept[k] {
            told.mapped(at, PAGE, &slice);
            continue;
        }
        let mapped = if lazy { map_lazy_told(physical, at, PAGE, slice, &mut told) } else { map_told(physical, at, PAGE, slice, &mut told) };
        if !mapped {
            return Some(false);
        }
    }
    Some(true)
}

/// [`map_alias`] of many ranges, in order.
pub fn map_aliases(ranges: &[(u64, u64, u64)]) -> bool {
    let _timed = Timed::begin(ranges.iter().map(|r| r.2 as usize / PAGE).sum());
    let _costed = Costed::begin(None);
    lift_thread();
    // (Views kept in the books alone, `VICTORY_SOFT_VIEWS=copies`, are noted
    // one after the other, with no call to stand in the host's queue for.)
    if side_by_side() <= 1 || soft_views() {
        if batched() {
            return aliases_together(ranges, soft_views());
        }
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    // By the page: the address, and the one whose page it is to show.
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages.iter().any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0)) {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    let mut ok = true;
    let mut at = 0;
    while at < pages.len() {
        let _busy = Busy::begin();
        let mut physical = physical();
        let mut ops: Vec<Op> = Vec::new();
        let mut touched = std::collections::HashSet::new();
        for &(to, from) in &pages[at..] {
            // A page the group changes already, or one it would be mapped
            // from: after it.
            if ops.len() == GROUP || touched.contains(&to) || from.is_some_and(|from| touched.contains(&from)) {
                break;
            }
            let slice = from.map(|from| physical.slice_at(from));
            ok &= !matches!(slice, Some(None));
            touched.insert(to);
            ops.push(Op::new(to, slice.flatten()));
            at += 1;
        }
        let _changing = victory_gpu::title_memory_remapping_in(|| ops_extent(&physical, &ops));
        ok &= change(&mut physical, ops);
    }
    ok
}

/// [`map_aliases`] one range after the other, as [`map_alias`] does each,
/// but under one taking of [`PHYSICAL`] and one change of mapping for each
/// run of ranges of up to [`GROUP`] pages ([`batched`]); stops at the first
/// that fails, as `all` does. Each range is unmapped and mapped whole before
/// the next looks at what its source shows, as one after the other.
fn aliases_together(ranges: &[(u64, u64, u64)], lazy: bool) -> bool {
    let mut at = 0;
    while at < ranges.len() {
        let (mut end, mut pages) = (at, 0);
        while end < ranges.len() && (end == at || pages + ranges[end].2 as usize / PAGE <= GROUP) {
            pages += ranges[end].2 as usize / PAGE;
            end += 1;
        }
        let group = &ranges[at..end];
        let _busy = Busy::begin();
        let mut physical = physical();
        // What any of them may take away for its moment (`None`: not known).
        let _changing = victory_gpu::title_memory_remapping_in(|| {
            group.iter().try_fold(None::<std::ops::Range<usize>>, |all, &(to, _, len)| {
                let one = remapping_extent(&physical, to as usize, len as usize)?;
                Some(Some(match all {
                    Some(all) => all.start.min(one.start)..all.end.max(one.end),
                    None => one,
                }))
            })?
        });
        saved(group.len() - 1, 0);
        for &(to, from, len) in group {
            if !alias_in(&mut physical, to as usize, from as usize, len as usize, lazy) {
                return false;
            }
        }
        at = end;
    }
    true
}

/// Maps (page number not 0) or unmaps each address; false if a page is not
/// the title's or the host refuses one.
fn scatter(wanted: &[(usize, usize)]) -> bool {
    let mut ok = true;
    let mut at = 0;
    while at < wanted.len() {
        let _busy = Busy::begin();
        let mut costed = Costed::begin(None);
        let mut ops: Vec<Op> = Vec::new();
        let mut physical = physical();
        if let Some(costed) = &mut costed {
            costed.waited = costed.started.elapsed().as_nanos() as u64;
        }
        {
            let table = page_table();
            let mut touched = std::collections::HashSet::new();
            for &(to, page) in &wanted[at..] {
                if ops.len() == GROUP || !touched.insert(to) {
                    break;
                }
                let slice = table.pages.get(&page).cloned();
                if page != 0 && slice.is_none() {
                    tracing::warn!(page, "XMemMapPhysicalPagesScatter: unknown page");
                    ok = false;
                }
                ops.push(Op::new(to, slice));
                at += 1;
            }
        }
        if let Some(costed) = &mut costed {
            costed.pages = Some(ops.len());
        }
        if side_by_side() <= 1 {
            // (Here by [`batched`]: one taking of the lock for the group.)
            saved(ops.len().saturating_sub(1), 0);
        }
        let _changing = victory_gpu::title_memory_remapping_in(|| ops_extent(&physical, &ops));
        ok &= change(&mut physical, ops);
    }
    ok
}

/// Pages changed under the locks at once.
const GROUP: usize = 64;

/// How many threads map a group of pages side by side (`VICTORY_MAP_THREADS`;
/// 8 unless set; 1: the caller alone, a page after the other; `auto`: 1 while
/// mapping takes little of the time, [`WIDE`] while the title streams as fast
/// as its pages are mapped, [`Busy`]).
///
/// shortcut: `auto` is not the default. The intro's diner was there in time
/// with it (one run, textures-d3), but in the dorm, where each call takes 0.3
/// ms of something that only one at a time gets (until a step of the mission,
/// after which it takes 0.01), 16 threads map no more pages than one, and the
/// groups hold the mapping lock: 260 ms a frame against 125 (textures-d4, -d2).
///
/// Mapping and unmapping a view wait for a lock that every protection change
/// of a view takes too, and our guards make 100,000 of those a second, from
/// many threads, in the world: 0.2 to 4 ms a page. One thread stands in that
/// queue once at a time. In a bench (60,000 views, five threads changing
/// protections) one thread mapped 1,500 pages a second, eight 30,000.
fn side_by_side() -> usize {
    // Diagnostics: 1 and 8 by turns.
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(on) = victory_gpu::switched("VICTORY_MAP_THREADS") {
        return if on { 8 } else { 1 };
    }
    match asked_threads() {
        Some(n) => n,
        None if BUSY.2.load(Ordering::Relaxed) => WIDE,
        None => 1,
    }
}

/// Threads while the title streams fast: they stand in the host's queue side
/// by side, each for a millisecond or two a page in the world's first seconds.
const WIDE: usize = 16;

/// `VICTORY_MAP_THREADS` as a number; `None`: by how much there is to map.
fn asked_threads() -> Option<usize> {
    static ASKED: LazyLock<Option<usize>> = LazyLock::new(|| {
        match std::env::var("VICTORY_MAP_THREADS") {
            Ok(v) if v.trim() == "auto" => None,
            v => Some(v.ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).clamp(1, 32)),
        }
    });
    *ASKED
}

/// Of the window under way: when it began, the nanoseconds spent mapping in
/// it; and whether the last one was busy.
static BUSY: (Mutex<Option<std::time::Instant>>, AtomicU64, std::sync::atomic::AtomicBool) =
    (Mutex::new(None), AtomicU64::new(0), std::sync::atomic::AtomicBool::new(false));

/// Counts the time a mapping call of the title's takes, as long as it lives.
/// More than a quarter of a window, and the calls are what loading waits for
/// (one thread of the title's makes them); less than a twentieth, they are
/// not any more.
struct Busy(std::time::Instant);

impl Busy {
    fn begin() -> Busy {
        Busy(std::time::Instant::now())
    }
}

/// Whether mapping is busy after a window of `window` with `spent` in it.
fn busy_after(was: bool, spent: std::time::Duration, window: std::time::Duration) -> bool {
    spent * if was { 20 } else { 4 } > window
}

impl Drop for Busy {
    fn drop(&mut self) {
        const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
        let now = std::time::Instant::now();
        let all = BUSY.1.fetch_add((now - self.0).as_nanos() as u64, Ordering::Relaxed) + (now - self.0).as_nanos() as u64;
        let mut began = BUSY.0.lock().unwrap_or_else(|e| e.into_inner());
        let window = now - *began.get_or_insert(self.0);
        if window < WINDOW {
            return;
        }
        *began = Some(now);
        BUSY.1.store(0, Ordering::Relaxed);
        let was = BUSY.2.load(Ordering::Relaxed);
        let is = busy_after(was, std::time::Duration::from_nanos(all), window);
        if was != is {
            BUSY.2.store(is, Ordering::Relaxed);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if asked_threads().is_none() && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                tracing::info!(
                    "title pages are mapped by {} (VICTORY_MAP_THREADS): {:.0} ms of the last {:.0} ms went into mapping calls",
                    if is { "several threads" } else { "the caller alone" },
                    all as f64 / 1e6,
                    window.as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// A page of address space to unmap and, with a slice, map anew.
struct Op {
    at: usize,
    slice: Option<Slice>,
    /// A view of this page alone is there, to be unmapped.
    had: bool,
    /// The placeholder is the page's own (or will be, after the unmapping).
    own: bool,
    /// The view there shows the page already, and stays ([`same_skip`]).
    kept: bool,
}

impl Op {
    fn new(at: usize, slice: Option<Slice>) -> Op {
        Op { at, slice, had: false, own: false, kept: false }
    }

    /// The system calls; whether the host did as asked.
    fn run(&self) -> bool {
        if self.kept {
            return true;
        }
        if self.had {
            // SAFETY: a view we mapped; it becomes a placeholder again.
            let gone = counted(Call::Unmap, || unsafe {
                UnmapViewOfFile2(
                    GetCurrentProcess(),
                    MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as *mut c_void },
                    MEM_PRESERVE_PLACEHOLDER,
                )
            });
            if gone == 0 {
                return false;
            }
        }
        let Some(slice) = &self.slice else {
            return true;
        };
        show(self.at, PAGE, slice, self.own)
    }
}

/// Does `ops`, each of another page, side by side: first what is noted of
/// the pages goes, then the system calls, then what is there now is noted.
/// With [`PHYSICAL`] and the change of mapping (`title_memory_remapping`)
/// held.
fn change(physical: &mut Physical, mut ops: Vec<Op>) -> bool {
    let (same, batch, keep) = (same_skip(), batched(), keeping(physical));
    // With [`batched`]: the unmappings told, and the views kept, as stretches
    // before the host's calls below.
    let (mut unmapping, mut kept): (Vec<(usize, usize)>, Vec<(usize, usize)>) = Default::default();
    for op in &mut ops {
        let there = physical
            .views
            .range(..=op.at)
            .next_back()
            .filter(|(base, view)| op.at < **base + view.0)
            .map(|(base, view)| (*base, view.0));
        match there {
            Some((base, PAGE)) if base == op.at => {
                if same && op.slice.as_ref().is_some_and(|slice| same_view(physical, op.at, PAGE, slice)) {
                    op.kept = true;
                    kept.push((op.at, PAGE));
                    continue;
                }
                if let Some((size, slice)) = physical.views.remove(&op.at) {
                    shown_mut().forget(op.at, size, &slice);
                }
                if batch {
                    unmapping.push((op.at, PAGE));
                } else {
                    victory_gpu::title_memory_unmapping(op.at, PAGE);
                }
                physical.holes.remove(&op.at);
                if unlazy(op.at) {
                    // Only in our books (`VICTORY_SOFT_VIEWS`): its own
                    // placeholder is there.
                    count(Soft::Gone, 1);
                    if op.slice.is_none() {
                        physical.holes.insert(op.at, PAGE);
                        if keep {
                            physical.pieces.one(op.at, PAGE);
                        }
                    }
                    op.own = true;
                    continue;
                }
                (op.had, op.own) = (true, lean());
            }
            // Part of a larger view.
            Some(_) => {
                unmap(physical, op.at, PAGE);
            }
            None => {}
        }
        if op.had {
            continue;
        }
        op.own = physical.holes.remove(&op.at) == Some(PAGE) && lean();
        if op.slice.is_some() && !op.own && lean() && keep && physical.pieces.own(op.at, PAGE) {
            // Its own placeholder, from a split before ([`keep_splits`]).
            op.own = true;
            tally(Kernel::Split, true, 1);
        }
        if op.slice.is_some() && !op.own {
            // Cut out of a larger placeholder here, not side by side: a
            // thread that maps a piece while others cut the same one can
            // fail.
            if split(op.at, PAGE) && keep {
                physical.pieces.one(op.at, PAGE);
            }
            op.own = true;
        }
    }
    if !unmapping.is_empty() {
        let n = unmapping.len();
        let runs = merged(unmapping);
        for &(at, len) in &runs {
            victory_gpu::title_memory_unmapping(at, len);
        }
        saved(0, n - runs.len());
    }
    if !kept.is_empty() {
        let n = kept.len();
        let runs = if batch { merged(kept) } else { kept };
        let opened: usize = runs.iter().map(|&(at, len)| victory_gpu::title_memory_kept(at, len)).sum();
        tally(Kernel::Protect, false, opened as u64);
        tally(Kernel::Unmap, true, n as u64);
        tally(Kernel::Map, true, n as u64);
        saved(0, n - runs.len());
    }
    let done = pool::all(ops);
    let mut ok = true;
    let mut told = Told::new(batch);
    for (op, done) in done {
        match op.slice {
            Some(slice) if done => {
                // As in `map` (a view kept: its pages were never forgotten).
                if !op.kept {
                    shown_mut().note(op.at, PAGE, &slice);
                }
                if PIECES_N.load(Ordering::Relaxed) != 0 {
                    physical.pieces.forget(op.at, PAGE);
                }
                told.mapped(op.at, PAGE, &slice);
                physical.views.insert(op.at, (PAGE, slice));
            }
            None if op.had && done => {
                physical.holes.insert(op.at, PAGE);
                if keep {
                    physical.pieces.one(op.at, PAGE);
                }
            }
            _ => ok &= done,
        }
    }
    drop(told);
    ok
}

/// The threads that do the system calls of [`change`].
mod pool {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    use super::{Op, side_by_side};

    struct Batch {
        ops: Vec<(Op, AtomicBool)>,
        next: AtomicUsize,
        /// Ops not done yet.
        left: AtomicUsize,
        over: (Mutex<bool>, Condvar),
    }

    impl Batch {
        /// Does ops until none is left to begin.
        fn work(&self) {
            loop {
                let i = self.next.fetch_add(1, Ordering::Relaxed);
                let Some((op, done)) = self.ops.get(i) else {
                    return;
                };
                done.store(op.run(), Ordering::Release);
                if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                    *self.over.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    self.over.1.notify_all();
                }
            }
        }
    }

    struct Pool {
        batches: Mutex<VecDeque<Arc<Batch>>>,
        more: Condvar,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        static STARTED: std::sync::Once = std::sync::Once::new();
        let pool = POOL.get_or_init(|| Pool { batches: Mutex::default(), more: Condvar::new() });
        STARTED.call_once(|| {
            let started = (1..super::asked_threads().unwrap_or(super::WIDE).max(side_by_side()))
                .filter(|i| std::thread::Builder::new().name(format!("mapping {i}")).spawn(|| serve(pool)).is_ok())
                .count();
            tracing::info!(started, "threads that map pages side by side (VICTORY_MAP_THREADS=1: none)");
        });
        pool
    }

    fn serve(pool: &Pool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        // SAFETY: a plain call on our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let Some(batch) = batches.front().cloned() else {
                batches = pool.more.wait(batches).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if batch.next.load(Ordering::Relaxed) >= batch.ops.len() {
                // All begun: nobody needs to see it any more.
                if batches.front().is_some_and(|b| Arc::ptr_eq(b, &batch)) {
                    batches.pop_front();
                }
                continue;
            }
            drop(batches);
            batch.work();
            batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Runs `ops`; each with whether the host did it.
    pub(super) fn all(ops: Vec<Op>) -> Vec<(Op, bool)> {
        // Waking the others takes longer than a few quick calls. (Here with
        // one thread asked for by `VICTORY_MAP_BATCH` alone: the caller's.)
        if ops.len() < 3 || (super::batched() && side_by_side() <= 1) {
            return ops
                .into_iter()
                .map(|op| {
                    let done = op.run();
                    (op, done)
                })
                .collect();
        }
        let n = ops.len();
        let batch = Arc::new(Batch {
            ops: ops.into_iter().map(|op| (op, AtomicBool::new(false))).collect(),
            next: AtomicUsize::new(0),
            left: AtomicUsize::new(n),
            over: Default::default(),
        });
        let pool = pool();
        pool.batches.lock().unwrap_or_else(|e| e.into_inner()).push_back(batch.clone());
        if n > side_by_side() {
            pool.more.notify_all();
        } else {
            (1..n).for_each(|_| pool.more.notify_one());
        }
        batch.work();
        let mut over = batch.over.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*over {
            over = batch.over.1.wait(over).unwrap_or_else(|e| e.into_inner());
        }
        drop(over);
        // No worker changes it any more (one may still hold it for a moment).
        batch
            .ops
            .iter()
            .map(|(op, done)| {
                let op = Op { at: op.at, slice: op.slice.clone(), had: op.had, own: op.own, kept: op.kept };
                (op, done.load(Ordering::Acquire))
            })
            .collect()
    }
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in one placeholder.
fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    map_told(physical, base, len, slice, &mut Told::new(false))
}

/// [`map`], the GPU side told by way of `told`.
fn map_told(physical: &mut Physical, base: usize, len: usize, slice: Slice, told: &mut Told) -> bool {
    let (own, known) = own_placeholder(physical, base, len);
    match show_split(base, len, &slice, own) {
        None => return false,
        // Mapped with no split, by what [`Pieces`] knew alone.
        Some(false) if known => tally(Kernel::Split, true, 1),
        Some(_) => {}
    }
    if PIECES_N.load(Ordering::Relaxed) != 0 {
        physical.pieces.forget(base, len);
    }
    // Noted before the GPU side is told: bytes DirectStorage put in earlier,
    // without notice at these addresses ([`pages_written`]), are there by
    // the time the copies of them go.
    shown_mut().note(base, len, &slice);
    told.mapped(base, len, &slice);
    physical.views.insert(base, (len, slice));
    true
}

/// Cuts `[base, base + len)` out of the placeholder it is in (which fails
/// harmlessly when the range is the whole placeholder); whether it did.
fn split(base: usize, len: usize) -> bool {
    // SAFETY: acts only on a placeholder.
    counted(Call::Split, || unsafe {
        VirtualFree(
            base as *mut c_void,
            len,
            MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
        )
    }) != 0
}

/// The system calls of [`map`]; `own`: the placeholder at `base` is `len`
/// long already.
fn show(base: usize, len: usize, slice: &Slice, own: bool) -> bool {
    show_split(base, len, slice, own).is_some()
}

/// [`show`]: `None` if it failed, else whether it split first (`own` was
/// false, or the first map failed).
fn show_split(base: usize, len: usize, slice: &Slice, own: bool) -> Option<bool> {
    let map_view = || {
        // SAFETY: maps the section over a placeholder; acts only on one.
        counted(Call::Map, || unsafe {
            MapViewOfFile3(
                slice.section.handle,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        })
    };
    let mut view = if own { map_view() } else { MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() } };
    let split_first = view.Value as usize != base;
    if split_first {
        split(base, len);
        view = map_view();
    }
    if view.Value as usize != base {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            error = %std::io::Error::last_os_error(),
            "mapping physical pages failed (not a placeholder?)"
        );
        return None;
    }
    if !slice.section.commit_shown(slice.index, base, len) {
        // SAFETY: the view just mapped, back to a placeholder.
        unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) };
        return None;
    }
    Some(split_first)
}

/// Commits the section pages a view shows (once per page, whichever view).
fn commit(base: usize, len: usize) -> bool {
    if on_wine() {
        return true; // sections are committed whole there
    }
    // SAFETY: `[base, base + len)` is a view of a reserved section.
    let try_commit = || !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null();
    if try_commit() {
        return true;
    }
    let error = std::io::Error::last_os_error();
    // At the commit limit: once more after the layer lets go of what it
    // keeps only for reuse.
    if at_limit(&error) && victory_gpu::free_spare_memory() > 0 && try_commit() {
        tracing::warn!(len, "physical pages committed once the layer let go of its spare memory");
        return true;
    }
    commit_refused(len, "physical pages", error);
    false
}

/// Whether `error` is the system's commit limit.
fn at_limit(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32)
}

/// Reports memory the host would not give: at the Windows commit limit to
/// `crashes.log`, since the title usually faults soon after on the null it
/// gets; otherwise as a warning.
fn commit_refused(len: usize, what: &str, error: std::io::Error) {
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: the buffer and size describe a writable PERFORMANCE_INFORMATION.
        let queried = unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0;
        victory_loader::log_crash(&commit_limit_message(
            len,
            what,
            &error,
            queried.then_some(&info),
        ));
    } else {
        tracing::warn!(len, %error, "committing {what} failed");
    }
}

fn commit_limit_message(
    len: usize,
    what: &str,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!(
        "VIctory: Windows commit limit reached while committing {len} bytes of {what}: {error}.\n"
    );
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

/// The title memory a change of `[base, base + len)` may take away for its
/// moment ([`unmap`]: the views it reaches into, whole), for texture reads by
/// range (`victory_gpu::title_memory_remapping_in`); `None` if not known.
/// Views do not overlap, so only the views at the two ends reach past it.
/// Ported from stellarr-studio/kelvaroq patch 0037 (GPL-3.0-or-later).
fn remapping_extent(physical: &Physical, base: usize, len: usize) -> Option<std::ops::Range<usize>> {
    if len == 0 || !base.is_multiple_of(PAGE) {
        return None;
    }
    let mut end = base.checked_add(len.checked_next_multiple_of(PAGE)?)?;
    let mut start = base;
    if let Some((&at, &(size, _))) = physical.views.range(..=base).next_back()
        && at.checked_add(size)? > base
    {
        start = at;
    }
    if let Some((&at, &(size, _))) = physical.views.range(..end).next_back() {
        end = end.max(at.checked_add(size)?);
    }
    Some(start..end)
}

/// [`remapping_extent`] of the pages [`change`] changes: from the first to
/// the end of the last.
fn ops_extent(physical: &Physical, ops: &[Op]) -> Option<std::ops::Range<usize>> {
    ops.iter().try_fold(None::<std::ops::Range<usize>>, |all, op| {
        let one = remapping_extent(physical, op.at, PAGE)?;
        Some(Some(match all {
            Some(all) => all.start.min(one.start)..all.end.max(one.end),
            None => one,
        }))
    })?
}

/// Returns `[base, base + len)` to placeholders; views reaching past it
/// are mapped again outside it.
fn unmap(physical: &mut Physical, base: usize, len: usize) {
    // No bytes: no view to return. The search below would still find the
    // view holding `base` and cut it in two there, and its range of views
    // starting inside would run backwards (which `BTreeMap` panics on).
    if len == 0 {
        return;
    }
    let end = base + len;
    // Views do not overlap: the one holding `base`, then those starting
    // inside (the GPU's page mappings make one view per page).
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(physical.views.range(base + 1..end).map(|(at, _)| *at))
        .collect();
    let keep = keeping(physical);
    if batched() && hit.len() > 1 {
        // What is noted of them goes first, the GPU side is told once a
        // stretch of views that touch, then the host's calls
        // ([`batched`]): each view still told before its own unmapping.
        let mut views: Vec<(usize, usize, Slice)> = Vec::with_capacity(hit.len());
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for at in hit {
            let Some((size, slice)) = physical.views.remove(&at) else {
                continue;
            };
            shown_mut().forget(at, size, &slice);
            if at < base || at + size > end {
                victory_gpu::title_memory_splitting(at, size);
            }
            push_run(&mut runs, at, size);
            views.push((at, size, slice));
        }
        for &(at, size) in &runs {
            victory_gpu::title_memory_unmapping(at, size);
        }
        saved(0, views.len() - runs.len());
        for (at, size, slice) in views {
            unmap_one(physical, base, end, at, size, slice, keep);
        }
        return;
    }
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        shown_mut().forget(at, size, &slice);
        if at < base || at + size > end {
            // Parts of it stay, and are mapped again below.
            victory_gpu::title_memory_splitting(at, size);
        }
        victory_gpu::title_memory_unmapping(at, size);
        unmap_one(physical, base, end, at, size, slice, keep);
    }
}

/// [`unmap`] of the view at `at` of `size` bytes, which shows `slice`, once
/// it is out of the books and the GPU side was told: the host's call, and
/// what stays of the view outside `[base, end)` mapped again. `keep`:
/// [`keep_splits`].
fn unmap_one(physical: &mut Physical, base: usize, end: usize, at: usize, size: usize, slice: Slice, keep: bool) {
    if unlazy(at) {
        // A view only in our books ([`map_lazy`]): no host view to
        // unmap; its own placeholder is there, and what stays of it
        // stays in the books.
        count(Soft::Gone, 1);
        if at >= base && at + size <= end {
            physical.holes.insert(at, size);
        }
        if keep {
            physical.pieces.one(at, size);
        }
        if at < base {
            map_lazy(physical, at, base - at, slice.clone());
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            map_lazy(physical, end, at + size - end, Slice { index, ..slice });
        }
        return;
    }
    // SAFETY: a view we mapped; it becomes a placeholder again.
    let gone = counted(Call::Unmap, || unsafe {
        UnmapViewOfFile2(
            GetCurrentProcess(),
            MEMORY_MAPPED_VIEW_ADDRESS {
                Value: at as *mut c_void,
            },
            MEM_PRESERVE_PLACEHOLDER,
        )
    });
    if gone != 0 && at >= base && at + size <= end {
        physical.holes.insert(at, size);
    }
    // The view's placeholder, whole: what is mapped again of it below is cut
    // out of it, and what is left between is known ([`keep_splits`]).
    if gone != 0 && keep {
        physical.pieces.one(at, size);
    }
    if at < base {
        map(physical, at, base - at, slice.clone());
    }
    if at + size > end {
        let index = slice.index + (end - at) / PAGE;
        map(physical, end, at + size - end, Slice { index, ..slice });
    }
}

// Views kept in our books alone (`VICTORY_SOFT_VIEWS=copies`): ported from
// trustno1-coder/VIctory-NVIDIA fb838e82 (27 Nov 2026), its `copies` mode
// alone, adapted: a view is made real under the lock of these books alone
// (`LAZY`), not under the views' (`PHYSICAL`), and the GPU side is told
// first with no lock of its own taken (`victory_gpu::title_memory_making_real`).

/// `VICTORY_SOFT_VIEWS` as asked, read from the environment alone (for
/// [`module`], before the log is open): `copies` is the one mode known here.
fn soft_asked() -> bool {
    std::env::var("VICTORY_SOFT_VIEWS").is_ok_and(|v| v.trim() == "copies")
}

/// Whether the GPU's page-mapping copies (`CopyPageMappingsBatchX`, into the
/// title's tiled heap: [`map_alias`]) keep their views in our books alone,
/// with no view of the host's until something touches them
/// (`VICTORY_SOFT_VIEWS=copies`; off unless asked for). Read once: a view in
/// the books cannot be told apart from a hole by the GPU side without the
/// hooks given here, so they stay for the whole run.
///
/// Why: every view of the host's is a call to map it (45 us) and one to
/// unmap it (93 us), each waiting for a lock of the kernel's that our guards'
/// protection changes take too. Upstream, in 143 s of run stream2: 445,503
/// maps (20.1 s) and 349,175 unmaps (32.6 s); the title's 3,294 page-mapping
/// copies took 33.7 s, one of them 467 ms of a frame of 608 (timeline
/// tl.120): freezes at scene cuts more than a lower average. A view kept in
/// the books is one split of a placeholder the first time its address is
/// used and no call after that.
///
/// Who needs the bytes at such a view, and how they get them:
/// - DirectStorage writes the pages by number, through the section's own
///   view ([`Section::window`]); the GPU side is told of every address that
///   shows them, these too ([`pages_written`]).
/// - The page-mapping copies take what the heap shows from the books
///   ([`Physical::slice_at`]).
/// - The GPU side's reads of title memory through `victory_gpu::host`'s one
///   function take such a view's bytes from the pages ([`soft_read`]); it
///   asks which memory is such a view ([`soft_runs`]) to take it for
///   committed and to read a texture there through a copy, and guards such
///   a view in its books, with no protection change (`victory_gpu::SoftViews`).
/// - Anything else that touches the memory, the title's CPU or our code: the
///   access faults, the GPU side's handler (first in the process) makes the
///   view a mapping of the host's ([`materialize_for`]) and the access is
///   made again; from then on it is a view as before, until it is unmapped.
///   What that handler does not see asks first: the GPU side's writes through
///   the kernel, the kernel's writes the runtime announces (file reads,
///   DirectStorage's memory destinations), the title's `XMemVirtualQuery`,
///   `VirtualFree` and `XMemVirtualAlloc` there, and, with this switch, its
///   `VirtualQuery` and `VirtualProtect` ([`title_virtual_query`]).
///   Not covered: another call of the host's the title makes itself with such
///   memory as an argument (the kernel would find a placeholder).
///
/// Upstream's other modes (`1`, `pool`: the title's own mapping calls too)
/// are not here: those views are the ones the title's CPU touches, and their
/// mapping calls go side by side in this tree (`VICTORY_MAP_THREADS`).
/// What a run must show (a line every 10 s): how many views were made real,
/// and by whose touch. If the title's code touches most of them, nothing is
/// gained (a fault and a map where a map was).
fn soft_views() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = soft_asked();
        if !on {
            if let Ok(v) = std::env::var("VICTORY_SOFT_VIEWS")
                && !matches!(v.trim(), "" | "0")
            {
                tracing::warn!(value = %v, "VICTORY_SOFT_VIEWS: only `copies` is known here; views are mapped as before");
            }
            return false;
        }
        use_soft_views();
        let said = std::thread::Builder::new().name("victory-soft-views".into()).spawn(|| {
            let mut before = ([0; SOFT_FIELDS], [0; 3]);
            loop {
                std::thread::sleep(std::time::Duration::from_secs(10));
                if let Some(line) = soft_line(&mut before, 10) {
                    tracing::info!("{line}");
                }
            }
        });
        tracing::info!(
            line = said.is_ok(),
            "views of the GPU's page-mapping copies are kept in the books alone until something touches them (VICTORY_SOFT_VIEWS=copies)"
        );
        true
    });
    *ON
}

/// Tells the GPU side how views in our books alone are read, asked about
/// and made real ([`soft_views`]).
fn use_soft_views() {
    victory_gpu::use_soft_views(victory_gpu::SoftViews {
        materialize: |at, len| materialize_for(at, len, Touch::Asked),
        fault: |at, code| materialize_for(at, 1, Touch::Fault(code)),
        read: soft_read,
        runs: soft_runs,
    });
}

/// The views in our books that are no host mapping yet: address, bytes and
/// what they show. Written with [`PHYSICAL`] held (after it), or, to make
/// one real, alone ([`materialize_for`]); read without either, so that the
/// many questions and reads of the GPU side about title memory cost no wait
/// behind a mapping call. Held across no touch of title memory, and across
/// no call out of this file but the host's mapping calls and the GPU side's
/// note of a view made real, which takes a lock of its own that is held
/// across nothing ([`materialize_for`]).
static LAZY: LazyLock<RwLock<BTreeMap<usize, (usize, Slice)>>> = LazyLock::new(Default::default);

/// How many views [`LAZY`] holds: none, and nothing is asked of it.
static LAZY_N: AtomicUsize = AtomicUsize::new(0);

/// How many views in [`LAZY`] touch each 256 MiB of the first 2^40 bytes
/// (where the title's memory is): what lies in a piece with none (the
/// title's heaps, which the GPU side reads far more often than its views)
/// is no question to [`LAZY`], which costs a lock and a search.
static LAZY_AT: [std::sync::atomic::AtomicU32; 1 << 12] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 12];

/// The pieces of [`LAZY_AT`], as a shift of the address.
const LAZY_PIECE: u32 = 28;

/// Notes in [`LAZY_AT`] that a view at `[base, base + len)` is in [`LAZY`]
/// (`there`), or no more.
fn lazy_at(base: usize, len: usize, there: bool) {
    for piece in base >> LAZY_PIECE..=(base + len.max(1) - 1) >> LAZY_PIECE {
        match LAZY_AT.get(piece) {
            Some(n) if there => n.fetch_add(1, Ordering::AcqRel),
            Some(n) => n.fetch_sub(1, Ordering::AcqRel),
            None => break,
        };
    }
}

/// Whether a view in [`LAZY`] may overlap `[at, at + len)`.
fn maybe_lazy(at: usize, len: usize) -> bool {
    if LAZY_N.load(Ordering::Acquire) == 0 {
        return false;
    }
    let (first, last) = (at >> LAZY_PIECE, at.saturating_add(len.max(1) - 1) >> LAZY_PIECE);
    // (A range over many pieces, or past them: [`LAZY`] says.)
    last - first >= 16 || last >= LAZY_AT.len() || LAZY_AT[first..=last].iter().any(|n| n.load(Ordering::Acquire) != 0)
}

type Books = BTreeMap<usize, (usize, Slice)>;

fn lazy_read() -> RwLockReadGuard<'static, Books> {
    LAZY.read().unwrap_or_else(|e| e.into_inner())
}

fn lazy_write() -> RwLockWriteGuard<'static, Books> {
    LAZY.write().unwrap_or_else(|e| e.into_inner())
}

/// Takes the view at `at` out of `lazy` ([`LAZY`] held); whether it was there.
fn unlazy_in(lazy: &mut Books, at: usize) -> bool {
    let Some((size, _)) = lazy.remove(&at) else {
        return false;
    };
    lazy_at(at, size, false);
    LAZY_N.fetch_sub(1, Ordering::AcqRel);
    true
}

/// Takes the view at `at` out of [`LAZY`]; whether it was in our books
/// alone (else it is a view of the host's, to be unmapped as one).
fn unlazy(at: usize) -> bool {
    if LAZY_N.load(Ordering::Acquire) == 0 {
        return false;
    }
    unlazy_in(&mut lazy_write(), at)
}

/// What is counted of the views in our books alone, since the start, for
/// the line every 10 s ([`soft_line`]).
#[derive(Clone, Copy)]
enum Soft {
    /// Views noted with no view of the host's.
    Noted = 0,
    /// Let go before anything touched them: no map, no unmap.
    Gone = 1,
    /// Made views of the host's.
    Real = 2,
    /// Of those made real: by a fault of code in the title's main image.
    FaultTitle = 3,
    /// By a fault of other code (ours, a library's, the system's).
    FaultOther = 4,
    /// Asked for by the GPU side ahead of a touch through the kernel.
    Asked = 5,
    /// By a call of the title's about the memory.
    TitleCall = 6,
    /// Reads of the GPU side served from the pages.
    Reads = 7,
    /// Their bytes.
    ReadBytes = 8,
    /// Views the host would not map when one was to be made real (left in
    /// the books).
    Refused = 9,
}

const SOFT_FIELDS: usize = 10;

static SOFT_N: [AtomicU64; SOFT_FIELDS] = [const { AtomicU64::new(0) }; SOFT_FIELDS];

fn count(what: Soft, n: u64) {
    SOFT_N[what as usize].fetch_add(n, Ordering::Relaxed);
}

/// [`SOFT_N`] since `before` held it, which holds it now.
fn soft_since(before: &mut [u64; SOFT_FIELDS]) -> [u64; SOFT_FIELDS] {
    let now: [u64; SOFT_FIELDS] = std::array::from_fn(|i| SOFT_N[i].load(Ordering::Relaxed));
    let since = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
    *before = now;
    since
}

/// The last access that made a view real by a fault: its address and the
/// code's, for a fault of the title's main image and for one of other code
/// (0: none yet). Said in the log's line, not from the fault handler.
static LAST_FAULT: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

/// The log's line about the views in our books alone over the last
/// `seconds` (since `before` held the counts, ours and the GPU side's
/// guards'), or `None` if there was nothing to say.
fn soft_line(before: &mut ([u64; SOFT_FIELDS], [u64; 3]), seconds: u64) -> Option<String> {
    let n = soft_since(&mut before.0);
    let guards = victory_gpu::soft_view_guards();
    let guarded: [u64; 3] = std::array::from_fn(|i| guards[i].wrapping_sub(before.1[i]));
    before.1 = guards;
    let now = LAZY_N.load(Ordering::Relaxed);
    if n.iter().all(|&n| n == 0) && now == 0 {
        return None;
    }
    let of = |what: Soft| n[what as usize];
    let image = crate::runtime::main_image().unwrap_or(0);
    let last = |i: usize| {
        let (at, code) = (LAST_FAULT[i].load(Ordering::Relaxed), LAST_FAULT[i + 1].load(Ordering::Relaxed));
        match (at, i) {
            (0, _) => String::new(),
            (_, 0) => format!(" (the last at {at:#x}, code title+{:#x})", code.wrapping_sub(image)),
            _ => format!(" (the last at {at:#x}, code {code:#x})"),
        }
    };
    Some(format!(
        "page-mapping copies' views kept in the books alone (VICTORY_SOFT_VIEWS=copies), last {seconds} s: {} noted with no view of the host's, \
         {} let go untouched (no map, no unmap); {} made views of the host's: {} by a fault of the title's code{}, {} by a fault of other code{}, \
         {} asked for by the GPU side, {} by a call of the title's, {} refused by the host; {} reads of the GPU side served from the pages ({} MB); \
         guarded in the books: {} blocks, {} more as other views of guarded pages; {} told as made real; {now} such views now",
        of(Soft::Noted),
        of(Soft::Gone),
        of(Soft::Real),
        of(Soft::FaultTitle),
        last(0),
        of(Soft::FaultOther),
        last(2),
        of(Soft::Asked),
        of(Soft::TitleCall),
        of(Soft::Refused),
        of(Soft::Reads),
        of(Soft::ReadBytes) >> 20,
        guarded[0],
        guarded[1],
        guarded[2],
    ))
}

/// [`map`], in the books alone ([`soft_views`]): the addresses become one
/// placeholder of their own, as the view would leave them, and the view is
/// noted and told of; no host view yet. Where they cannot be made one
/// placeholder, or the section has no view of ours, the view is mapped now,
/// as [`map`] does.
fn map_lazy(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    map_lazy_told(physical, base, len, slice, &mut Told::new(false))
}

/// [`map_lazy`], the GPU side told by way of `told`.
fn map_lazy_told(physical: &mut Physical, base: usize, len: usize, slice: Slice, told: &mut Told) -> bool {
    // The pages are committed now, as mapping a view commits them: the GPU
    // side reads them through views of the section ([`soft_read`]; its own,
    // where it puts bytes in beside a guard), and a page nothing has written
    // yet would fault there. Through the section's view, once a page
    // ([`Section::window`]); without that view (`VICTORY_SECTION_WINDOW=0`)
    // a view of the host's, as before.
    if slice.section.window(slice.index, len / PAGE).is_none() {
        return map_told(physical, base, len, slice, told);
    }
    let own = physical.holes.remove(&base) == Some(len);
    if !own {
        let keep = keeping(physical);
        if keep && physical.pieces.own(base, len) {
            // Its own placeholder, from a split before ([`keep_splits`]).
            tally(Kernel::Split, true, 1);
            tally(Kernel::Query, true, 1);
        } else {
            let cut = split(base, len);
            if cut && keep {
                physical.pieces.one(base, len);
            }
            if cut && lookups() {
                // Cut out: one placeholder of its own ([`lookups`]).
                tally(Kernel::Query, true, 1);
            } else if !one_placeholder_there(base, len) {
                return map_told(physical, base, len, slice, told);
            }
        }
    }
    // (Its placeholder is the view's from now on.)
    if PIECES_N.load(Ordering::Relaxed) != 0 {
        physical.pieces.forget(base, len);
    }
    // Known as in the books alone before the GPU side is told of the view: a
    // refresh that guards it in between would find a placeholder of the
    // host's, take the block for not there, and leave it out of its copies
    // until the next mapping there.
    {
        let mut lazy = lazy_write();
        lazy_at(base, len, true);
        match lazy.insert(base, (len, slice.clone())) {
            Some((before, _)) => lazy_at(base, before, false),
            None => {
                LAZY_N.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
    shown_mut().note(base, len, &slice);
    told.mapped(base, len, &slice);
    physical.views.insert(base, (len, slice));
    count(Soft::Noted, 1);
    true
}

/// Whether `[base, base + len)` is one placeholder, exactly (Windows asked).
fn one_placeholder_there(base: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::VirtualQuery;
    tally(Kernel::Query, false, 1);
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(base as *const c_void, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_RESERVE
        && info.AllocationBase as usize == base
        && info.BaseAddress as usize == base
        && info.RegionSize == len
}

/// For the GPU side (`victory_gpu::SoftViews::read`): if a view in our
/// books alone holds `at`, its bytes from there on, to its end or `len` at
/// most, are copied from the pages to `to`: `(true, bytes copied)`. Else
/// `(false, n)`: the next `n` bytes, `len` at most, are in no such view.
/// (A view whose section has no view of ours, [`Section::window`], is made
/// a mapping of the host's and answered as the second.)
fn soft_read(at: usize, to: *mut u8, len: usize) -> (bool, usize) {
    if len == 0 || !maybe_lazy(at, len) {
        return (false, len);
    }
    let found = {
        let lazy = lazy_read();
        match lazy.range(..=at).next_back().filter(|(base, view)| at < **base + view.0) {
            Some((&base, (size, slice))) => Ok((base, *size, slice.clone())),
            None => Err(lazy.range(at..).next().map_or(len, |(&next, _)| (next - at).min(len))),
        }
    };
    let (base, size, slice) = match found {
        Ok(view) => view,
        Err(n) => return (false, n),
    };
    let n = (base + size - at).min(len);
    let (first, within) = ((at - base) / PAGE, (at - base) % PAGE);
    // Committed, as the view would be when mapped: a page nothing wrote
    // reads as zeros, as it would there. (The section is held: its view
    // stands while the bytes are copied, whatever the title unmaps.)
    let Some(window) = slice.section.window(slice.index + first, (within + n).div_ceil(PAGE)) else {
        materialize_for(at, n, Touch::Asked);
        return (false, n);
    };
    // SAFETY: `n` committed bytes of the section's view; the caller's `to`
    // holds as many. The title's writes to the pages race as on the console.
    unsafe { std::ptr::copy_nonoverlapping((window + within) as *const u8, to, n) };
    count(Soft::Reads, 1);
    count(Soft::ReadBytes, n as u64);
    (true, n)
}

/// For the GPU side (`victory_gpu::SoftViews::runs`): the parts of
/// `[at, at + len)` that views in our books alone show, in order, those
/// that touch as one: (address, bytes).
fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if len == 0 || !maybe_lazy(at, len) {
        return runs;
    }
    let end = at.saturating_add(len);
    let lazy = lazy_read();
    let first = lazy.range(..=at).next_back().filter(|(base, view)| **base + view.0 > at).map(|(&base, view)| (base, view.0));
    let rest = lazy.range(at.saturating_add(1)..end.max(at.saturating_add(1))).map(|(&base, view)| (base, view.0));
    for (base, size) in first.into_iter().chain(rest) {
        let (from, to) = (base.max(at), (base + size).min(end));
        match runs.last_mut() {
            Some((start, bytes)) if *start + *bytes == from => *bytes += to - from,
            _ => runs.push((from, to - from)),
        }
    }
    runs
}

/// What made a view in our books alone a view of the host's.
#[derive(Clone, Copy)]
enum Touch {
    /// An access that faulted, of the code at this address.
    Fault(usize),
    /// The GPU side, ahead of a touch through the kernel.
    Asked,
    /// A call of the title's about the memory.
    TitleCall,
}

/// Whether `code` lies in the title's main image.
fn title_code(code: usize) -> bool {
    static SIZE: AtomicUsize = AtomicUsize::new(0);
    let Some(base) = crate::runtime::main_image() else {
        return false;
    };
    let mut size = SIZE.load(Ordering::Relaxed);
    if size == 0 {
        // SAFETY: a mapped image: its headers are there (the DOS header's
        // offset of the PE header, and that header's size of the image).
        size = unsafe {
            let pe = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
            ((pe + 0x50) as *const u32).read_unaligned() as usize
        };
        SIZE.store(size, Ordering::Relaxed);
    }
    (base..base + size).contains(&code)
}

/// Makes the views in our books alone ([`soft_views`]) that overlap
/// `[at, at + len)` host views, read-write; whether there were any (then an
/// access that faulted there is made again), and none of them the host
/// refused. For the GPU side's fault handler and its other touches of title
/// memory, and the title's calls below.
///
/// On any thread, holding any lock of ours (a fault of our own code): it
/// takes [`LAZY`] alone and, inside it, [`SHOWN`] to read, neither of which
/// is held across a touch of title memory or a call that could wait for
/// either (nothing takes [`LAZY`] with [`SHOWN`] held); not
/// [`PHYSICAL`] (a mapping call holds it while it tells the GPU side, which
/// takes locks of its own that a faulting thread may hold), nor anything of
/// the GPU side's but the list its fault handler keeps
/// (`victory_gpu::title_memory_making_real`). A mapping call that unmaps or
/// maps the view anew takes it out of [`LAZY`] first ([`unlazy`]), so it
/// waits for this and then finds a view of the host's to unmap, or finds
/// it gone; a guard of the GPU side that asks whether the block is such a
/// view waits for this too, and then finds a view of the host's.
fn materialize_for(at: usize, len: usize, touch: Touch) -> bool {
    if !maybe_lazy(at, len.max(1)) {
        return false;
    }
    let end = at.saturating_add(len.max(1));
    let overlapping = |lazy: &Books| -> Vec<usize> {
        lazy.range(..end).rev().take_while(|&(&base, view)| base + view.0 > at).map(|(&base, _)| base).collect()
    };
    if overlapping(&lazy_read()).is_empty() {
        return false;
    }
    let mut lazy = lazy_write();
    let mut all = true;
    for base in overlapping(&lazy) {
        let Some((size, slice)) = lazy.get(&base).cloned() else {
            continue;
        };
        // Every other address that shows its pages: written by way of this
        // one from now on, with no fault.
        let others: Vec<usize> = {
            let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
            (0..size / PAGE)
                .flat_map(|k| shown.at(&Slice { index: slice.index + k, section: slice.section.clone() }))
                .map(|(other, _)| other)
                .filter(|&other| !(base..base + size).contains(&other))
                .collect()
        };
        // Told before the view is there ([`victory_gpu::title_memory_making_real`]).
        victory_gpu::title_memory_making_real(base, size, &others);
        // Its own placeholder is there ([`map_lazy`]).
        if !show(base, size, &slice, true) {
            // (Left in the books, read from its pages; what was told only
            // makes it and the others copied again.)
            count(Soft::Refused, 1);
            all = false;
            continue;
        }
        unlazy_in(&mut lazy, base);
        count(Soft::Real, 1);
        match touch {
            Touch::Fault(code) => {
                let title = title_code(code);
                count(if title { Soft::FaultTitle } else { Soft::FaultOther }, 1);
                let last = if title { 0 } else { 2 };
                LAST_FAULT[last].store(at, Ordering::Relaxed);
                LAST_FAULT[last + 1].store(code, Ordering::Relaxed);
            }
            Touch::Asked => count(Soft::Asked, 1),
            Touch::TitleCall => count(Soft::TitleCall, 1),
        }
    }
    drop(lazy);
    all
}

/// The title's own `VirtualQuery`, while views are kept in the books alone
/// ([`soft_views`]): such a view at the address is a view to the title, not
/// the placeholder the host has.
extern "system" fn title_virtual_query(address: *const c_void, out: *mut MEMORY_BASIC_INFORMATION, size: usize) -> usize {
    use windows_sys::Win32::System::Memory::VirtualQuery;
    materialize_for(address as usize, 1, Touch::TitleCall);
    // SAFETY: the title's own arguments.
    unsafe { VirtualQuery(address, out, size) }
}

/// The title's own `VirtualProtect`, as [`title_virtual_query`].
extern "system" fn title_virtual_protect(address: *const c_void, size: usize, protect: u32, old: *mut u32) -> BOOL {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    materialize_for(address as usize, size, Touch::TitleCall);
    // SAFETY: the title's own arguments.
    unsafe { VirtualProtect(address, size, protect, old) }
}

/// The oldest layout we know; newer titles pass other flag values (Minecraft
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// The title's budget and our process's commit as what it uses. No tools
/// memory: a retail console.
// shortcut: all fields are filled whatever the flags ask for, and use is
// not split by bandwidth class (GPU-optimal use reads 0); track
// allocations per class if a title budgets from that field.
pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    let (gpu_optimal, standard) = victory_gpu::console::current().title_memory();
    let own = TITLE_SECTION_BYTES.load(Ordering::Relaxed) + TITLE_PRIVATE_BYTES.load(Ordering::Relaxed);
    let stats = WorkingSet {
        title_limit: gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed),
        title_used: if xmem_used_title() { own } else { counters.PagefileUsage },
        gpu_optimal_limit: gpu_optimal,
        ..Default::default()
    };
    // What the title is told, logged at the first asking and at every
    // 1,024th: "used" is all the process has committed, the layer's own
    // memory and the card's included (27 GB in run 60's gameplay against a
    // limit of 13.5 GB). A title that budgets its streaming from these two
    // figures believes it is far over its limit.
    // shortcut: the figure is not yet the title's own memory alone (its
    // heaps and the pages it mapped); count those if this line shows the
    // title asking.
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    if asked.is_multiple_of(1024) {
        tracing::info!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            used_mb = stats.title_used >> 20,
            process_mb = counters.PagefileUsage >> 20,
            own_mb = own >> 20,
            told = if xmem_used_title() { "its own" } else { "the process's" },
            "the title asks how much memory it uses (VICTORY_XMEM_USED=title: told its own)"
        );
    }
    // SAFETY: checked non-null; the title passes room for the structure.
    unsafe { out.write(stats) };
    1
}

/// Hands title memory (standard, in 2 MiB pages) to the system. The other
/// transfers involve tools memory, which a retail console has none of.
pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::info!(kind, size, "XMemTransferMemory");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = victory_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

/// The title's own `VirtualFree` did as asked: what [`Pieces`] knows there
/// follows ([`keep_splits`]). Joined (`MEM_COALESCE_PLACEHOLDERS`) or split
/// out (`MEM_PRESERVE_PLACEHOLDER`), `[at, at + size)` is one placeholder;
/// let go, nothing is known there.
fn placeholders_changed(at: usize, size: usize, kind: u32) {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
    let mut physical = physical();
    if !keeping(&mut physical) || kind & MEM_RELEASE == 0 {
        return;
    }
    let pieces = &mut physical.pieces;
    if kind & MEM_COALESCE_PLACEHOLDERS != 0 && size != 0 {
        pieces.forget(at, size);
        pieces.one(at, size);
    } else if kind & MEM_PRESERVE_PLACEHOLDER != 0 && size != 0 {
        pieces.one(at, size);
    } else {
        let len = if size != 0 { size } else { pieces.0.get(&at).copied().unwrap_or(1) };
        pieces.forget(at, len);
    }
}

/// The title's own `VirtualFree`. What the GPU side noted of the memory goes
/// first: the address may be other memory's the moment it is free.
extern "system" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
    // After the GPU's page-mapping copies asked for before, which may map
    // from or over this memory (`VICTORY_PAGE_MAP_ASIDE`; all of them when
    // the size is not given).
    match size {
        0 => victory_gpu::queue::pages_aside_settled(),
        _ => victory_gpu::queue::pages_aside_settled_over(&[(address as u64, (address as u64).saturating_add(size as u64))]),
    }
    // A view in our books alone there (`VICTORY_SOFT_VIEWS`) is a view to the
    // title (whose calls on it then fail as they did), not the placeholder
    // the host has.
    materialize_for(address as usize, size, Touch::TitleCall);
    // Splitting and joining placeholders changes nothing they show.
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
        victory_gpu::title_memory_freed(address as usize, size);
        victory_gpu::title_memory_unprotected(address as usize, size);
    }
    // What the title's own memory loses ([`TITLE_PRIVATE_BYTES`]).
    const MEM_DECOMMIT: u32 = 0x4000;
    let freeing = if xmem_used_title() && kind & (MEM_RELEASE | MEM_DECOMMIT) != 0 && !address.is_null() {
        committed_private(address as usize, if kind & MEM_RELEASE != 0 { 0 } else { size })
    } else {
        0
    };
    // SAFETY: the title's own arguments.
    let done = unsafe { VirtualFree(address, size, kind) };
    if done != 0 && PIECES_N.load(Ordering::Relaxed) != 0 {
        placeholders_changed(address as usize, size, kind);
    }
    if done != 0 && freeing > 0 {
        let _ = TITLE_PRIVATE_BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(freeing)));
    }
    done
}

pub(crate) fn module() -> HleModule {
    // The title's `VirtualQuery` and `VirtualProtect` are ours only while
    // views are kept in the books alone (asked of the environment here, not
    // of [`soft_views`], which says what it does to a log not open yet).
    let asks = [
        crate::HleExport { name: "VirtualQuery", address: title_virtual_query as *const () as usize },
        crate::HleExport { name: "VirtualProtect", address: title_virtual_protect as *const () as usize },
    ];
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll", "kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"],
        exports: soft_asked().then_some(asks).into_iter().flatten().chain([
            crate::HleExport { name: "VirtualFree", address: title_virtual_free as *const () as usize },
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ])
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The protections the title asks for, by whether the GPU only reads
    /// them (another fork's test).
    #[test]
    fn gpu_read_only_protections() {
        for (protect, read_only) in [
            (0x1004, true),   // CPU read-write, GPU read-only
            (0x1404, true),   // write-combined, GPU read-only
            (0x8404, true),   // write-combined, GPU execute-read
            (0x801, true),    // no access either side
            (0x2404, false),  // write-combined, GPU read-write
            (0x2004, false),  // cached, GPU read-write
            (0x22004, false), // GPU read-write, coherent
            (0x1_0004, false), // GPU execute-read-write
            (0x4, false),     // the CPU alone
        ] {
            assert_eq!(gpu_read_only(protect), read_only, "{protect:#x}");
        }
    }

    fn query(address: *const c_void) -> BasicInformation {
        // SAFETY: plain data; zero is a valid value.
        let mut info: BasicInformation = unsafe { std::mem::zeroed() };
        // SAFETY: a pseudo handle needs no closing.
        let process = unsafe { GetCurrentProcess() };
        assert_eq!(XMemVirtualQuery(process, address, &mut info), 1);
        info
    }

    #[test]
    fn alloc_honours_alignment_and_frees() {
        for (field, align) in [(0, 16), (4, 16), (0xc, 4096), (0x10, 64 * 1024)] {
            let attributes = field << ALIGNMENT_SHIFT | 1 << 29; // a graphics type
            let p = XMemAlloc(100, attributes);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            // SAFETY: 100 bytes were allocated.
            unsafe { p.cast::<u8>().write_bytes(0xab, 100) };
            XMemFree(p, attributes);
        }
        let p = XMemAlloc(4096, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        XMemFree(p, ALLOC_32BIT);
    }

    #[test]
    fn virtual_alloc_meets_console_constraints() {
        const GPU_READ_WRITE: u32 = 0x2000;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            PAGES_2M | MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | 7 << 12, // 40-bit addresses
            PAGE_READWRITE | GPU_READ_WRITE,
        );
        assert!(!p.is_null());
        assert_eq!(p as usize % (2 * MIB), 0);
        assert!((p as usize) < 1 << 40);
        let info = query(p);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert_eq!(info.host.Protect, PAGE_READWRITE);
        assert_eq!(info.flags & GRAPHICS, GRAPHICS);
        // Write-watched, for the GPU side's copies.
        let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
        // SAFETY: room for `count` addresses.
        let watched = unsafe {
            windows_sys::Win32::System::Memory::GetWriteWatch(
                0,
                p,
                4 * MIB,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(watched, 0);
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        assert_eq!(query(p).flags, 0);
        // No address field: above the 32-bit range and below 2^40, where
        // the console keeps it.
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            16 << 30,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null() && (p as usize) >= 1 << 32, "{p:p}");
        assert!((p as usize) + (16 << 30) <= 1 << 40, "{p:p}");
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn transfers_shrink_the_title_budget() {
        let mut before = WorkingSet::default();
        assert_eq!(XMemGetWorkingSetStatistics(0x2000_0001, &mut before), 1);
        assert!(before.title_used > 0);
        assert_eq!(XMemTransferMemory(0, 128 * MIB - 1), 1);
        assert_eq!(XMemTransferMemory(2, MIB), 0, "no tools memory");
        let standard = victory_gpu::console::current().title_memory().1;
        assert_eq!(XMemTransferMemory(0, standard), 0, "over budget");
        let mut after = WorkingSet::default();
        XMemGetWorkingSetStatistics(0x2000_0001, &mut after);
        assert_eq!(before.title_limit - after.title_limit, 128 * MIB);
    }

    #[test]
    fn statistics_have_the_console_layout() {
        assert_eq!(size_of::<WorkingSet>(), 0x50);
        assert_eq!(size_of::<BasicInformation>(), 0x40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 0x28);
    }

    #[test]
    fn commit_limit_report_includes_request_and_system_commit() {
        let error = std::io::Error::from_raw_os_error(ERROR_COMMITMENT_LIMIT as i32);
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = commit_limit_message(4 * MIB, "physical pages", &error, Some(&info));
        assert!(report.contains("4194304 bytes of physical pages"));
        assert!(report.contains("2 MiB of 3 MiB in use"));
        let fallback = commit_limit_message(4 * MIB, "virtual memory", &error, None);
        assert!(fallback.contains("4194304 bytes of virtual memory"));
        for report in [&report, &fallback] {
            assert!(report.contains("os error 1455"));
            assert!(report.contains("Windows paging file size"));
        }
        assert!(!fallback.contains("System commit:"));
    }

    /// Page numbers: one after the other while they fit the title's 21 bits,
    /// then the freed ones again, never one held nor one the title cuts.
    #[test]
    fn page_numbers_freed_are_given_again_within_the_title_s_21_bits() {
        let section = physical_sections(1, false).expect("a section").remove(0);
        let slice = || Slice { section: section.clone(), index: 0 };
        let f = |k: usize| FIRST_PAGE + k * FRAMES;
        let mut table = Pages { next_page: FIRST_PAGE, pages: HashMap::new() };
        // As before: one after the other from the first.
        assert_eq!(table.take(3), Some(f(0)));
        assert_eq!(table.take(1), Some(f(3)));
        assert_eq!(table.next_page, f(4));
        // The last numbers that fit.
        table.next_page = PAGE_LIMIT - 2 * FRAMES;
        assert_eq!(table.take(2), Some(PAGE_LIMIT - 2 * FRAMES));
        assert_eq!(table.next_page, PAGE_LIMIT);
        // Then freed runs from the first: 0, 1 and 3 are held.
        for k in [0, 1, 3] {
            table.pages.insert(f(k), slice());
        }
        assert_eq!(table.take(1), Some(f(2)));
        table.pages.insert(f(2), slice());
        assert_eq!(table.take(2), Some(f(4)));
        assert_eq!(table.next_page, f(6));
        // A cursor: the next run comes after the last, not the lowest.
        table.pages.remove(&f(0));
        assert_eq!(table.take(1), Some(f(6)));
        // Round once: from the cursor to the limit, then from the first.
        table.next_page = PAGE_LIMIT - FRAMES;
        table.pages.insert(PAGE_LIMIT - FRAMES, slice());
        assert_eq!(table.take(1), Some(f(0)));
        // None: more than there are, or no run long enough anywhere.
        assert_eq!(table.take(usize::MAX), None);
        assert_eq!(table.take((PAGE_LIMIT - FIRST_PAGE) / FRAMES + 1), None);
        assert_eq!(table.take((PAGE_LIMIT - FIRST_PAGE) / FRAMES), None);
        // Every number given survives the title's `>> 4`, 21 bits, `<< 4`.
        let p = table.take(1).expect("a number");
        assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        assert!(!table.pages.contains_key(&p));
    }

    /// `VICTORY_UMA_POOL`'s slabs: pages one after the other in two of them
    /// map as one range (two views), show what was written into each, and
    /// slabs within the budget need no commit of their own.
    #[test]
    fn a_pool_of_slabs_maps_over_its_seam() {
        let sections = physical_sections(SLAB + 1, true).expect("slabs");
        assert_eq!(sections.iter().map(|s| s.pages).collect::<Vec<_>>(), [SLAB, 1]);
        // (Reserved only if the budget or the host said no.)
        let budget = std::env::var("VICTORY_UMA_POOL_COMMIT_MB").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(8192);
        if budget >= 65 && !on_wine() {
            assert!(sections.iter().all(|s| s.whole));
        }
        // The first slab's last page and the second's only one, numbered one
        // after the other as an allocation numbers them.
        let numbers = {
            let mut table = page_table_mut();
            let first = table.next_page;
            table.next_page += 2 * FRAMES;
            table.pages.insert(first, Slice { section: sections[0].clone(), index: SLAB - 1 });
            table.pages.insert(first + FRAMES, Slice { section: sections[1].clone(), index: 0 });
            [first, first + FRAMES]
        };
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 2 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        assert!(write_physical(&numbers, PAGE - 4, &[1, 2, 3, 4, 5, 6, 7, 8]));
        assert_eq!(XMemMapPhysicalPages(a, 2, numbers.as_ptr()), a);
        // SAFETY: both pages are mapped read-write.
        unsafe {
            let seam = a.cast::<u8>().add(PAGE - 4);
            assert_eq!(std::slice::from_raw_parts(seam, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
            seam.add(4).write(9);
        }
        assert_eq!(query(a.wrapping_byte_add(PAGE)).host.State, MEM_COMMIT);
        let mut window = page_window(&numbers[1..], 0, 8).expect("one run");
        assert_eq!(window.bytes()[0], 9);
        drop(window);
        assert_eq!(XMemMapPhysicalPages(a, 2, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, numbers.as_ptr()), 1);
    }

    #[test]
    fn physical_pages_map_alias_and_unmap() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        assert_eq!(n, 3);
        // Packed into 21 bits as `number >> 4`, as the title keeps them.
        for p in pages {
            assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        }
        // Reservations of 64 KiB pages, as titles make them for mapping.
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        // What a change of the middle page takes away for its moment: the
        // whole view it lies in; not known off the page grid or past the
        // top of the address space.
        {
            let table = physical();
            let base = a as usize;
            let (&view, &(size, _)) = table.views.range(..=base + PAGE).next_back().unwrap();
            assert!(view <= base + PAGE && base + 2 * PAGE <= view + size);
            assert_eq!(remapping_extent(&table, base + PAGE, 1), Some(view..view + size));
            assert_eq!(remapping_extent(&table, base + 1, PAGE), None);
            assert_eq!(remapping_extent(&table, usize::MAX - PAGE + 1, PAGE), None);
            assert_eq!(remapping_extent(&table, base, 0), None);
        }

        // The same page at a second address shows the same bytes.
        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, pages[2..].as_ptr()),
            at(b, 1)
        );
        // SAFETY: both pages are mapped read-write.
        unsafe {
            at(a, 2).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
            a.cast::<u8>().write(1);
        }
        // Writes into pages (DirectStorage's) show through their views.
        assert!(write_physical(&pages[2..], 1, &[9]));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(b, 1).cast::<u8>().add(1).read() }, 9);

        // Unmapping the middle page keeps its neighbours.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(at(a, 2)).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 7);

        // A scattered page lands in the hole.
        let addresses = [at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, pages.as_ptr()),
            1
        );
        // SAFETY: page 0 is now mapped at both `a` and `a + PAGE`.
        assert_eq!(unsafe { at(a, 1).cast::<u8>().read() }, 1);
        // Page number 0 unmaps.
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, [0usize].as_ptr()),
            1
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        // The GPU's page-mapping copy: what `a + 2 pages` shows, at `b`.
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 7);
        assert!(map_alias(b as u64, 0, PAGE as u64));
        assert_eq!(query(b).host.State, MEM_RESERVE);
        assert!(!map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
        assert_eq!(XMemIsToolsMemAvailable(), 0);
    }

    /// Views of the page-mapping copies kept in the books alone
    /// (`VICTORY_SOFT_VIEWS=copies`): the host has a placeholder, the GPU
    /// side's reads take the bytes from the pages and are told where such
    /// views are; mapped anew or unmapped they change with no view of the
    /// host's; a touch of the CPU's maps one with its page's bytes, and it is
    /// a view as any other from then on. (Port of fb838e82's test,
    /// trustno1-coder/VIctory-NVIDIA, to the copies alone.)
    #[test]
    fn copies_in_the_books_alone_are_read_from_their_pages() {
        use_soft_views();
        let counted = |what: Soft| SOFT_N[what as usize].load(Ordering::Relaxed);
        let before = [Soft::Noted, Soft::Gone, Soft::Real, Soft::FaultOther, Soft::Reads].map(counted);
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), 4 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let (pool, heap) = (reserve(), reserve());
        assert!(pool != 0 && heap != 0);
        let lazy = |at: usize| lazy_read().contains_key(&at);
        // What the host has there, not asking the runtime.
        let host = |at: usize| {
            use windows_sys::Win32::System::Memory::VirtualQuery;
            // SAFETY: plain data filled in by the query.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a valid out pointer of the right size.
            unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
            info.State
        };
        let read = |at: usize, len: usize| {
            let mut out = vec![0xeeu8; len];
            let answer = soft_read(at, out.as_mut_ptr(), len);
            (answer, out)
        };
        let alias = |to: usize, from: usize| alias_as(to as u64, from as u64, PAGE as u64, true);
        // The title maps its pool (views of the host's), DirectStorage fills
        // the pages by number, and the GPU maps them into the heap out of
        // order.
        assert_eq!(XMemMapPhysicalPages(pool as *mut c_void, 4, pages.as_ptr()) as usize, pool);
        for k in 0..4 {
            assert!(write_physical(&pages[k..k + 1], 0, &vec![k as u8 + 1; PAGE]));
        }
        for (to, from) in [(0, 2), (1, 0), (2, 3)] {
            assert!(alias(heap + to * PAGE, pool + from * PAGE));
        }
        for k in 0..4 {
            assert_eq!(lazy(heap + k * PAGE), k < 3);
            assert_eq!(host(heap + k * PAGE), MEM_RESERVE);
        }
        // Where such views are: those that touch as one, cut to the range.
        assert_eq!(soft_runs(heap, 4 * PAGE), [(heap, 3 * PAGE)]);
        assert_eq!(soft_runs(heap + PAGE / 2, PAGE), [(heap + PAGE / 2, PAGE)]);
        assert!(soft_runs(heap + 3 * PAGE, PAGE).is_empty());
        assert!(soft_runs(pool, 4 * PAGE).is_empty());
        // Their bytes, a view at a time; from inside one, to its end.
        for (k, byte) in [(0, 3), (1, 1), (2, 4)] {
            let ((from_pages, n), out) = read(heap + k * PAGE, 3 * PAGE);
            assert!(from_pages);
            assert_eq!(n, PAGE);
            assert!(out[..PAGE].iter().all(|&b| b == byte) && out[PAGE..].iter().all(|&b| b == 0xee), "page {k}");
        }
        let (answer, out) = read(heap + PAGE - 4, 8);
        assert_eq!((answer, &out[..]), ((true, 4), &[3, 3, 3, 3, 0xee, 0xee, 0xee, 0xee][..]));
        // No such view there: as much as was asked (or up to the next one).
        assert_eq!(read(heap + 3 * PAGE, PAGE).0, (false, PAGE));
        // None of that made a view of the host's.
        assert!((0..3).all(|k| lazy(heap + k * PAGE) && host(heap + k * PAGE) == MEM_RESERVE));
        // Mapped anew in the books: the other page's bytes.
        assert!(alias(heap, pool + PAGE));
        assert!(lazy(heap) && host(heap) == MEM_RESERVE);
        assert_eq!(read(heap, 1), ((true, 1), vec![2]));
        // Unmapped: gone, with no view of the host's ever there.
        assert!(alias_as((heap + PAGE) as u64, 0, PAGE as u64, true));
        assert!(!lazy(heap + PAGE) && !physical().views.contains_key(&(heap + PAGE)));
        assert_eq!(soft_runs(heap, 4 * PAGE), [(heap, PAGE), (heap + 2 * PAGE, PAGE)]);
        assert_eq!(read(heap + PAGE, 2 * PAGE).0, (false, PAGE));
        // The CPU touches one: the handler maps it with its page's bytes,
        // and a write through it lands in the page, which the pool shows.
        // SAFETY: mapped in the title's eyes; the fault handler maps it.
        assert_eq!(unsafe { ((heap + 2 * PAGE) as *const u8).read_volatile() }, 4);
        assert!(!lazy(heap + 2 * PAGE));
        assert_eq!(host(heap + 2 * PAGE), MEM_COMMIT);
        // SAFETY: mapped now, read-write.
        unsafe { ((heap + 2 * PAGE) as *mut u8).write_volatile(77) };
        // SAFETY: the pool's view of the same page.
        assert_eq!(unsafe { ((pool + 3 * PAGE) as *const u8).read_volatile() }, 77);
        assert_eq!(read(heap + 2 * PAGE, 1).0, (false, 1));
        // The title's question about one: committed memory.
        assert!(lazy(heap));
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        assert_ne!(title_virtual_query(heap as *const c_void, &mut info, size_of_val(&info)), 0);
        assert_eq!(info.State, MEM_COMMIT);
        assert!(!lazy(heap));
        // Counted (other tests count too: at least these).
        let after = [Soft::Noted, Soft::Gone, Soft::Real, Soft::FaultOther, Soft::Reads].map(counted);
        for (i, least) in [4, 2, 2, 1, 5].into_iter().enumerate() {
            assert!(after[i] - before[i] >= least, "count {i}: {} to {}", before[i], after[i]);
        }
        let line = soft_line(&mut ([0; SOFT_FIELDS], [0; 3]), 10).expect("something to say");
        assert!(line.contains("noted with no view of the host's") && line.contains("by a fault of other code (the last at"), "{line}");
        assert!(alias_as(heap as u64, 0, 4 * PAGE as u64, true));
        assert_eq!(host(heap + 2 * PAGE), MEM_RESERVE);
        XMemMapPhysicalPages(pool as *mut c_void, 4, std::ptr::null());
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// A thread that reads a mapped page in place, as the GPU side reads a
    /// texture, never meets the moment in which the runtime has taken the
    /// page's view away to map it again: mapping the same pages at the same
    /// address unmaps the view and maps a new one, and without the lock the
    /// reader faults on a page "reserved, never committed" (the crashes of
    /// runs 71 and 74).
    #[test]
    fn a_read_in_place_never_meets_the_gap_of_a_remapping() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            3 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        // SAFETY: mapped read-write.
        unsafe { a.cast::<u8>().write(1) };
        let first = a as usize;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let reader = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut reads = 0u64;
                // (Once at least: the mapping thread may be done before this
                // one's first turn.)
                while reads == 0 || !stop.load(Ordering::Relaxed) {
                    let _reading = victory_gpu::title_memory_reading();
                    // SAFETY: the page is mapped whenever no change of
                    // mapping is under way, and none is while `_reading`
                    // is held.
                    assert_eq!(unsafe { (first as *const u8).read_volatile() }, 1);
                    reads += 1;
                }
                reads
            })
        };
        for _ in 0..2000 {
            // The same pages at the same address: the view goes and comes
            // back, with the same bytes.
            assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        }
        stop.store(true, Ordering::Relaxed);
        assert!(reader.join().expect("the reader never faulted") > 0);
        assert_eq!(XMemMapPhysicalPages(a, 3, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// A title thread that reads and writes a page of a view while other
    /// pages of the view are unmapped and mapped again, as the console lets
    /// it: the page was never given up.
    #[test]
    fn a_title_thread_goes_on_using_the_rest_of_a_view() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pages = allocate(4);
        for _ in 0..200 {
            // A new reservation each time: the pieces of a view cut up stay
            // cut up.
            let a = XMemVirtualAlloc(
                std::ptr::null_mut(),
                4 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            );
            assert!(!a.is_null());
            assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
            let (first, stop) = (a as usize, AtomicBool::new(false));
            // SAFETY: mapped read-write.
            unsafe { (first as *mut u64).write_volatile(0) };
            std::thread::scope(|s| {
                let title = s.spawn(|| {
                    let mut n = 0u64;
                    // SAFETY (the block): the first page is the title's all
                    // the time; a fault would end the process.
                    unsafe {
                        while !stop.load(Ordering::Relaxed) {
                            assert_eq!((first as *const u64).read_volatile(), n);
                            n += 1;
                            (first as *mut u64).write_volatile(n);
                        }
                    }
                    n
                });
                // SAFETY: as above.
                while !title.is_finished() && unsafe { (first as *const u64).read_volatile() } < 100 {}
                for page in [3, 2, 1] {
                    let at = a.wrapping_byte_add(page * PAGE);
                    assert_eq!(XMemMapPhysicalPages(at, 1, std::ptr::null()), at);
                    assert_eq!(XMemMapPhysicalPages(at, 1, pages[page..].as_ptr()), at);
                }
                stop.store(true, Ordering::Relaxed);
                assert!(title.join().expect("the title's thread never faulted") > 0);
            });
            assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// Many pages in one call: mapped, moved over each other's addresses,
    /// given twice in one list, copied by the GPU's mappings and unmapped.
    #[test]
    fn a_scatter_of_many_pages_is_what_one_after_the_other_is() {
        const N: usize = 200;
        let pages = allocate(N);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 2 * N * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let at = |k: usize| (a + k * PAGE) as *mut c_void;
        let first = |k: usize| at(k).cast::<u64>();
        for round in 0..4_usize {
            // Every address shows another page each round.
            let to: Vec<*mut c_void> = (0..N).map(|i| at((i + 7 * round) % N)).collect();
            assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()), 1);
            for i in 0..N {
                // SAFETY: mapped read-write.
                unsafe {
                    if round > 0 {
                        assert_eq!(first((i + 7 * round) % N).read(), (1000 * (round - 1) + i) as u64);
                    }
                    first((i + 7 * round) % N).write((1000 * round + i) as u64);
                }
            }
        }
        // The GPU's copies of the mappings, in ranges and one by one; a page
        // mapped from one the same call has mapped shows the same.
        let half = (N / 2 * PAGE) as u64;
        let (from, to) = (a as u64, at(N) as u64);
        assert!(map_aliases(&[(to, from, half), (to + half, to, half)]));
        for k in 0..N / 2 {
            // SAFETY: mapped read-write.
            unsafe {
                assert_eq!(first(N + k).read(), first(k).read());
                assert_eq!(first(N + N / 2 + k).read(), first(k).read());
                first(N + k).write(5);
                assert_eq!(first(k).read(), 5);
            }
        }
        // An address twice: the last one counts; page 0 unmaps.
        let to = [at(0), at(1), at(0), at(2), at(3), at(0)];
        let what = [pages[5], pages[6], 0, 0, pages[7], pages[8]];
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), 6, what.as_ptr()), 1);
        assert_eq!(query(at(2)).host.State, MEM_RESERVE);
        // SAFETY: mapped read-write; the same page at both.
        unsafe {
            first(0).write(77);
            assert_eq!(XMemMapPhysicalPagesScatter([at(2), at(4), at(6)].as_ptr(), 3, [pages[8]; 3].as_ptr()), 1);
            assert_eq!((first(2).read(), first(4).read(), first(6).read()), (77, 77, 77));
        }
        // A page the title does not own.
        assert_eq!(XMemMapPhysicalPagesScatter([at(0), at(1)].as_ptr(), 2, [pages[0], 1].as_ptr()), 0);
        // All gone, also parts of a larger view.
        assert_eq!(XMemMapPhysicalPages(at(0), 4, std::ptr::null()), at(0));
        // SAFETY: placeholders of ours, nothing mapped in them.
        unsafe { VirtualFree(at(0), 4 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */) };
        assert_eq!(XMemMapPhysicalPages(at(0), 4, pages.as_ptr()), at(0));
        assert!(map_aliases(&[(a as u64, 0, (2 * N * PAGE) as u64)]));
        assert!((0..2 * N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert!(physical().views.range(a..a + 2 * N * PAGE).next().is_none());
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// Pages keep what they hold however often they are mapped, moved and
    /// unmapped without a commit or a split of their own.
    #[test]
    fn pages_mapped_again_hold_what_they_held() {
        let pages = allocate(3);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        for round in 0..6_usize {
            for (k, page) in pages.iter().enumerate() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, page), to);
                let first = to.cast::<u64>();
                // SAFETY: mapped read-write; the far end of the page too.
                unsafe {
                    if round > 0 {
                        assert_eq!(first.read(), (round * 16 + k - 16) as u64);
                        assert_eq!(first.add(PAGE / 8 - 1).read(), k as u64);
                    }
                    first.write((round * 16 + k) as u64);
                    first.add(PAGE / 8 - 1).write(k as u64);
                }
            }
            for k in 0..pages.len() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, std::ptr::null()), to);
                assert_eq!(query(to).host.State, MEM_RESERVE);
            }
            // The title joins what it unmapped: the next view splits it anew.
            if round == 3 {
                // SAFETY: placeholders of ours, nothing mapped in them.
                unsafe {
                    VirtualFree(a, 8 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */)
                };
            }
        }
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_no_pages_changes_nothing() {
        let pages = allocate(2);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        // SAFETY: both pages are mapped read-write.
        unsafe { a.cast::<u8>().write(5) };
        let second = a.wrapping_byte_add(PAGE);

        // A count of 0 at the start of a view, inside it and past it: with
        // pages, without (an unmap), and as the GPU's page-mapping copy.
        for at in [a, second, a.wrapping_byte_add(2 * PAGE)] {
            assert_eq!(XMemMapPhysicalPages(at, 0, pages.as_ptr()), at);
            assert_eq!(XMemMapPhysicalPages(at, 0, std::ptr::null()), at);
            assert!(map_alias(at as u64, a as u64, 0));
            assert!(map_alias(at as u64, 0, 0));
        }

        // The view is still the one view it was.
        let view = physical().views.get(&(a as usize)).map(|v| v.0);
        assert_eq!(view, Some(2 * PAGE));
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(second).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 5);

        // A count of 1 still unmaps that page alone.
        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        assert_eq!(query(second).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// What a title that maps and unmaps pages all the time costs the
    /// workers that write others: 24 threads look pages up, fill one and
    /// tell of it, as a request does, while one maps.
    /// `cargo test --release -p victory-hle --lib map_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn map_bench() {
        use std::sync::atomic::AtomicU64;
        use std::time::{Duration, Instant};
        let pages = allocate(1024);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 1024 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        for mapping in [false, true] {
            let (done, waited, worst, maps) =
                (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
            let until = Instant::now() + Duration::from_secs(3);
            std::thread::scope(|s| {
                if mapping {
                    s.spawn(|| {
                        let at: Vec<*mut c_void> = (0..256).map(|i| (a + i * PAGE) as *mut c_void).collect();
                        while Instant::now() < until {
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, pages.as_ptr()), 1);
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, std::ptr::null()), 1);
                            maps.fetch_add(512, Ordering::Relaxed);
                        }
                    });
                }
                for t in 0..24 {
                    let (pages, done, waited, worst) = (&pages, &done, &waited, &worst);
                    s.spawn(move || {
                        let mut i = 256 + t * 16;
                        while Instant::now() < until {
                            let page = &pages[i..=i];
                            i = if i == 256 + t * 16 + 15 { 256 + t * 16 } else { i + 1 };
                            let began = Instant::now();
                            assert!(pages_known(page, 0, PAGE));
                            let mut window = page_window(page, 0, PAGE).unwrap();
                            let looked = began.elapsed();
                            window.bytes().fill(t as u8);
                            let began = Instant::now();
                            pages_written(page, 0, PAGE);
                            let took = (looked + began.elapsed()).as_nanos() as u64;
                            waited.fetch_add(took, Ordering::Relaxed);
                            worst.fetch_max(took, Ordering::Relaxed);
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            let n = done.load(Ordering::Relaxed).max(1);
            println!(
                "mapping {mapping}: {:.0} requests/s, {:.1} us of each on lookups and notices (worst {:.1} ms); {:.0} maps/s",
                n as f64 / 3.0,
                waited.load(Ordering::Relaxed) as f64 / n as f64 / 1e3,
                worst.load(Ordering::Relaxed) as f64 / 1e6,
                maps.load(Ordering::Relaxed) as f64 / 3.0
            );
        }
        assert_eq!(XMemFreePhysicalPages(1024, pages.as_ptr()), 1);
    }

    /// `n` pages of one new allocation.
    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        assert_eq!(given, n);
        pages
    }

    /// The bytes of one page, through a view of our own.
    fn page_bytes(page: usize) -> Vec<u8> {
        let slice = page_table().pages.get(&page).cloned().expect("known page");
        View::map(&slice, 1).expect("mapped").bytes().to_vec()
    }

    #[test]
    fn runs_group_consecutive_pages_of_one_allocation() {
        let (a, b) = (allocate(3), allocate(1));
        let lengths = |pages: &[usize], offset, len| {
            runs(pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>())
        };
        assert_eq!(lengths(&a, 0, 3 * PAGE), Some(vec![3]));
        // Only the pages the bytes reach.
        assert_eq!(lengths(&a, PAGE + 5, 10), Some(vec![1]));
        assert_eq!(lengths(&a, PAGE - 1, 2), Some(vec![2]));
        assert_eq!(lengths(&a, 0, 0), Some(vec![]));
        // Out of order, or across allocations: one run each.
        assert_eq!(
            lengths(&[a[0], a[2], a[1]], 0, 3 * PAGE),
            Some(vec![1, 1, 1])
        );
        assert_eq!(lengths(&[a[1], a[2], b[0]], 0, 3 * PAGE), Some(vec![2, 1]));
        // A slice that follows on in another section starts a run.
        assert_eq!(lengths(&[b[0], a[1]], 0, 2 * PAGE), Some(vec![1, 1]));
        // Too few pages for the bytes, or an unknown one.
        assert_eq!(lengths(&a, 0, 3 * PAGE + 1), None);
        assert_eq!(lengths(&[a[0], 0x10], 0, 2 * PAGE), None);
        assert_eq!(lengths(&a, usize::MAX, 2), None);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn writes_cross_runs_and_allocations() {
        let (a, b) = (allocate(2), allocate(1));
        let pages = [a[0], a[1], b[0]];
        let data: Vec<u8> = (0..2 * PAGE + 64).map(|i| (i * 7 % 251) as u8).collect();
        let offset = PAGE - 32;
        // Past the third page: the second run is too short.
        assert!(!write_physical(&pages, offset, &data));
        assert!(write_physical(&pages, offset, &data[..2 * PAGE]));
        let seen: Vec<u8> = pages.iter().flat_map(|&p| page_bytes(p)).collect();
        assert!(seen[..offset].iter().all(|&b| b == 0), "before the offset");
        assert_eq!(seen[offset..offset + 2 * PAGE], data[..2 * PAGE]);
        assert!(seen[offset + 2 * PAGE..].iter().all(|&b| b == 0), "after");
        assert!(
            !write_physical(&[a[0], 0x10], 0, &data[..PAGE + 1]),
            "unknown page"
        );
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// Pages say where the title has them mapped, byte for byte (after
    /// fork PR #571's test; its runs are whole pages).
    #[test]
    fn pages_say_where_they_are_mapped() {
        let pages = allocate(3);
        let reserve = |n: usize| {
            let at = XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert!(!at.is_null());
            at
        };
        // `b` keeps a page unmapped at either end, so that no run at `b`
        // ever touches one at `a`, wherever the host puts the two.
        let (a, b) = (reserve(3), reserve(4));
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty(), "mapped nowhere");
        // All three at `a`; the last two at `b`, from its second page on.
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        let second = b.wrapping_byte_add(PAGE);
        assert_eq!(XMemMapPhysicalPages(second, 2, pages[1..].as_ptr()), second);
        let (a, second) = (a as usize, second as usize);
        let sorted = |mut runs: Vec<(usize, usize)>| {
            runs.sort_unstable();
            runs
        };
        assert_eq!(shown_at(&pages, 0, PAGE), vec![(a, PAGE)]);
        // A request for part of a page names those bytes alone.
        assert_eq!(shown_at(&pages, 0x4000, 0x3000), vec![(a + 0x4000, 0x3000)]);
        // Across two pages, shown at two addresses each: one run at each.
        assert_eq!(
            shown_at(&pages, PAGE + 1, PAGE),
            sorted(vec![(a + PAGE + 1, PAGE), (second + 1, PAGE)])
        );
        // A page unmapped in the middle of a view: the rest still shows.
        let middle = (a + PAGE) as *mut c_void;
        assert_eq!(XMemMapPhysicalPages(middle, 1, std::ptr::null()), middle);
        assert_eq!(
            shown_at(&pages, 0, 3 * PAGE),
            sorted(vec![(a, PAGE), (a + 2 * PAGE, PAGE), (second, 2 * PAGE)])
        );
        // Too few pages for the bytes: nothing (the write fails too).
        assert!(shown_at(&pages, 0, 3 * PAGE + 1).is_empty());
        for (at, n) in [(a, 3), (second, 2)] {
            let at = at as *mut c_void;
            assert_eq!(XMemMapPhysicalPages(at, n, std::ptr::null()), at);
        }
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty());
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// The switches of package BB turned on for this thread (bits as
    /// [`forced`] takes them), and the kernel calls counted on it from zero.
    fn force(bits: u8) {
        FORCED.set(bits);
        TALLY.set([0; 12]);
    }

    /// Kernel calls made and left out on this thread since the last look:
    /// `(made, left out)` of `kind`.
    fn tallied(kind: Kernel) -> (u64, u64) {
        let all = TALLY.get();
        (all[kind as usize], all[kind as usize + 6])
    }

    #[test]
    fn pieces_cut_in_three_and_forget_what_overlaps() {
        let pages = |p: &Pieces| p.0.iter().map(|(&a, &n)| (a / PAGE, n / PAGE)).collect::<Vec<_>>();
        let mut p = Pieces::default();
        p.one(0, 8 * PAGE);
        assert!(p.own(0, 8 * PAGE));
        assert_eq!(p.holding(2 * PAGE, PAGE), Some((0, 8 * PAGE)));
        p.one(2 * PAGE, PAGE);
        assert_eq!(pages(&p), [(0, 2), (2, 1), (3, 5)]);
        // Not held by one known placeholder (over two): what overlaps goes.
        p.one(PAGE, 2 * PAGE);
        assert_eq!(pages(&p), [(1, 2), (3, 5)]);
        p.forget(4 * PAGE, 1);
        assert_eq!(pages(&p), [(1, 2)]);
        p.forget(0, PAGE);
        assert!(p.own(PAGE, 2 * PAGE));
        p.forget(2 * PAGE, 0);
        assert!(p.0.is_empty());
        assert_eq!(p.holding(usize::MAX - 4, 8), None);
    }

    #[test]
    fn runs_join_what_touches() {
        let mut runs = Vec::new();
        for (at, len) in [(0, 2), (2, 3), (6, 1), (7, 1), (3, 1)] {
            push_run(&mut runs, at, len);
        }
        assert_eq!(runs, [(0, 5), (6, 2), (3, 1)]);
        assert_eq!(merged(vec![(6, 1), (0, 2), (2, 3), (7, 1), (9, 1)]), [(0, 5), (6, 2), (9, 1)]);
        assert_eq!(merged(vec![(0, 4), (1, 1)]), [(0, 4)]);
        assert_eq!(gaps(&[true, false, false, true, false]), [(1, 2), (4, 1)]);
        assert!(gaps(&[true, true]).is_empty());
    }

    /// `VICTORY_MAP_SAME_SKIP` (and `VICTORY_MAP_BATCH`): the same pages at
    /// the same address keep their views, with no call of the host's; the
    /// pages hold what they held; anything else goes the usual way.
    #[test]
    fn the_same_pages_mapped_again_keep_their_views() {
        force(1 | 8);
        let pages = allocate(6);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        // Two views: pages 0-2 one after the other, then 4 and 3 (two runs).
        let order = [pages[0], pages[1], pages[2], pages[4], pages[3]];
        assert_eq!(XMemMapPhysicalPages(a, 5, order.as_ptr()), a);
        // SAFETY: mapped read-write.
        unsafe { (0..5).for_each(|k| at(k).cast::<u8>().write(k as u8 + 1)) };
        let views = |range: std::ops::Range<usize>| {
            physical().views.range(range).map(|(&at, &(n, _))| (at, n)).collect::<Vec<_>>()
        };
        let before = views(a as usize..a as usize + 8 * PAGE);
        force(1 | 8);
        assert_eq!(XMemMapPhysicalPages(a, 5, order.as_ptr()), a);
        assert_eq!((tallied(Kernel::Unmap), tallied(Kernel::Map)), ((0, 3), (0, 3)));
        assert_eq!(views(a as usize..a as usize + 8 * PAGE), before);
        // SAFETY: still mapped read-write.
        unsafe { (0..5).for_each(|k| assert_eq!(at(k).cast::<u8>().read(), k as u8 + 1)) };
        assert_eq!(query(at(4)).host.State, MEM_COMMIT);
        // Other pages at one of the addresses: the usual way.
        force(1 | 8);
        assert_eq!(XMemMapPhysicalPages(at(3), 1, pages[3..].as_ptr()), at(3));
        assert!(tallied(Kernel::Unmap).0 > 0 && tallied(Kernel::Map).0 > 0);
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(3).cast::<u8>().read() }, 5);
        // One page at each of 4 addresses, twice: the second time no host call
        // on this thread (and none on the mapping threads).
        let to = [at(5), at(6), at(7), at(0)];
        let what = [pages[5], pages[5], pages[1], pages[0]];
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), 4, what.as_ptr()), 1);
        force(1 | 8);
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), 4, what.as_ptr()), 1);
        assert_eq!(tallied(Kernel::Unmap).0 + tallied(Kernel::Map).0, 0);
        assert_eq!(tallied(Kernel::Map).1, 4);
        // SAFETY: mapped read-write; pages 5 at two addresses.
        unsafe {
            at(5).cast::<u8>().write(9);
            assert_eq!(at(6).cast::<u8>().read(), 9);
            assert_eq!(at(0).cast::<u8>().read(), 1);
        }
        FORCED.set(0);
        assert_eq!(XMemMapPhysicalPages(a, 8, std::ptr::null()), a);
        assert!((0..8).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert_eq!(XMemFreePhysicalPages(6, pages.as_ptr()), 1);
    }

    /// The page-mapping copies with `VICTORY_MAP_SAME_SKIP`: pages that show
    /// what they are to show stay, the others are unmapped and mapped.
    #[test]
    fn copies_of_the_same_pages_keep_their_views() {
        let pages = allocate(3);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let (pool, heap) = (reserve(), reserve());
        assert!(pool != 0 && heap != 0);
        assert_eq!(XMemMapPhysicalPages(pool as *mut c_void, 3, pages.as_ptr()) as usize, pool);
        // SAFETY: mapped read-write.
        unsafe { (0..3).for_each(|k| ((pool + k * PAGE) as *mut u8).write(k as u8 + 1)) };
        // The heap shows pool pages 0 and 2 at its first and last page.
        assert!(alias_as(heap as u64, pool as u64, PAGE as u64, false));
        assert!(alias_as((heap + 2 * PAGE) as u64, (pool + 2 * PAGE) as u64, PAGE as u64, false));
        force(1);
        // All three again: the first and the last stay.
        assert!(alias_as(heap as u64, pool as u64, 3 * PAGE as u64, false));
        assert_eq!(tallied(Kernel::Map), (1, 2));
        // SAFETY: mapped read-write.
        unsafe { (0..3).for_each(|k| assert_eq!(((heap + k * PAGE) as *const u8).read(), k as u8 + 1)) };
        // Overlapping, or unmapping: the usual way.
        force(1);
        assert!(!alias_as(pool as u64, pool as u64, PAGE as u64, false));
        assert!(alias_as(heap as u64, 0, 3 * PAGE as u64, false));
        assert_eq!(tallied(Kernel::Map).1, 0);
        assert!((0..3).all(|k| query((heap + k * PAGE) as *const c_void).host.State == MEM_RESERVE));
        FORCED.set(0);
        assert_eq!(XMemMapPhysicalPages(pool as *mut c_void, 3, std::ptr::null()) as usize, pool);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// `VICTORY_MAP_KEEP_SPLITS`: a view let go, and its pages mapped one by
    /// one, then one page in the middle of a view changed: no split that
    /// fails, and the pages hold what they held.
    #[test]
    fn kept_splits_leave_no_split_that_fails() {
        let pages = allocate(4);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 4 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        force(2);
        assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
        // SAFETY: mapped read-write.
        unsafe { (0..4).for_each(|k| at(k).cast::<u8>().write(k as u8 + 1)) };
        assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        force(2);
        for k in [1, 3, 0, 2] {
            assert_eq!(XMemMapPhysicalPages(at(k), 1, pages[k..].as_ptr()), at(k));
        }
        // Two cut out of the view's placeholder; the other two were their own
        // by then (without the books: two more splits, which fail).
        assert_eq!(tallied(Kernel::Split), (2, 2));
        assert_eq!(tallied(Kernel::Map).0, 4);
        // SAFETY: mapped read-write.
        unsafe { (0..4).for_each(|k| assert_eq!(at(k).cast::<u8>().read(), k as u8 + 1)) };
        // One view again, then its second page alone: the view is mapped again
        // on either side, and the page with no split before it.
        assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        // SAFETY: placeholders of ours, nothing mapped in them.
        unsafe { VirtualFree(a, 4 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */) };
        // (What the title's own join tells the books, and the holes it
        // leaves stale, which would hide what the books do.)
        {
            let mut physical = physical();
            physical.pieces.forget(a as usize, 4 * PAGE);
            physical.pieces.one(a as usize, 4 * PAGE);
            physical.holes.retain(|&at, _| !(a as usize..a as usize + 4 * PAGE).contains(&at));
        }
        assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
        force(2);
        assert_eq!(XMemMapPhysicalPages(at(1), 1, pages[2..].as_ptr()), at(1));
        assert_eq!(tallied(Kernel::Split), (2, 1));
        // SAFETY: mapped read-write.
        unsafe { assert_eq!((at(0).cast::<u8>().read(), at(1).cast::<u8>().read(), at(2).cast::<u8>().read()), (1, 3, 3)) };
        FORCED.set(0);
        assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_is_busy_from_a_quarter_of_the_time_to_a_twentieth() {
        let ms = std::time::Duration::from_millis;
        assert!(!busy_after(false, ms(60), ms(250)) && busy_after(false, ms(70), ms(250)));
        assert!(busy_after(true, ms(15), ms(250)) && !busy_after(true, ms(12), ms(250)));
        // A window without a call, then one short one.
        assert!(!busy_after(true, ms(5), ms(4000)));
    }

    #[test]
    fn page_windows_cover_one_run_in_place() {
        let (a, b) = (allocate(3), allocate(1));
        let mut window = page_window(&a, PAGE + 3, PAGE).expect("one run");
        assert_eq!(window.bytes().len(), PAGE);
        window.bytes().fill(0x5a);
        drop(window);
        let (second, third) = (page_bytes(a[1]), page_bytes(a[2]));
        assert!(second[..3].iter().all(|&b| b == 0));
        assert!(second[3..].iter().all(|&b| b == 0x5a));
        assert!(third[..3].iter().all(|&b| b == 0x5a));
        assert!(third[3..].iter().all(|&b| b == 0));
        // Several runs, or an unknown page: no window.
        assert!(page_window(&[a[0], b[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[a[1], a[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[0x10], 0, 1).is_none());
        // One page of several is still one run.
        assert!(page_window(&[a[0], b[0]], 0, PAGE).is_some());
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }
}
