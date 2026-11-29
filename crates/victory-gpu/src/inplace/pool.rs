//! The title's physical pages as committed sections the card can open
//! (`VICTORY_UMA_POOL`), and the heaps opened on them; ported by hand from
//! stellarr-studio/kelvaroq patch 0063 ("after XCL f3b15b9", GPL-3.0-or-later).
//!
//! The runtime (`victory-hle` xmem) makes the page pool of 64 MiB slabs,
//! each a pagefile section made with `SEC_COMMIT` while [`PoolCommit`] has
//! room ([`commit_limit`]), else reserved as before. Only a committed section
//! can be opened with `OpenExistingHeapFromFileMapping` (this file's probe
//! notes: a reserved one is refused). Such a heap is the section, not a view
//! of it: a buffer placed over the whole slab stays valid whatever the title
//! maps where, so what reads through it names the physical offset the title
//! address shows at that moment, and must find it again each time
//! ([`resolve_memo`], at each submission: the title can map other pages at the
//! address after a list was recorded).
//!
//! What it costs, on the card (theirs, RTX 5080): opening a 64 MiB section
//! took 4.1 ms and added its full size to the working set, and each opened
//! section was charged in full to the shared GPU memory, whatever was read
//! of it. Hence the two budgets, which are not optional:
//! - at most `VICTORY_UMA_POOL_OPEN_MB` (256) of sections open at once
//!   ([`open_limit`]); a slab is let go only once it has not been used for
//!   [`IDLE_MS`], so that the budget cannot turn into an opening a frame;
//! - at most `VICTORY_UMA_POOL_COMMIT_MB` (8192) of system commit for slabs
//!   ([`commit_limit`]): Windows charges a section's commit from its making
//!   until its last owner lets go, and a heap the card opened is an owner
//!   that can outlive the title's handle and every view ([`PoolCommit`]).
//!
//! On a PC with 16 GB or less the pool is refused unless both budgets are
//! given ([`uma_pool`]). Every switch here is read once: a section is made
//! committed or not when the title allocates its pages.
//!
//! Never for tiles: a heap of this kind given to `UpdateTileMappings`
//! removes the device (`crate::tiles` admits only heaps of the card's own
//! memory). Never over a view the runtime keeps in its books alone
//! (`VICTORY_SOFT_VIEWS`): such a slab is not opened until the view is made
//! real ([`resolve_in`]).

use super::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const MIB: u64 = 1 << 20;

/// A PC with this much memory or less needs both budgets given: 16 GB as
/// Windows reports it (a little under 16 GiB), with room for rounding.
const SMALL_PC: u64 = (16 << 30) + (512 << 20);

/// A slab open for this long without a use may be let go for another.
pub(crate) const IDLE_MS: u64 = 2_000;

fn megabytes(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok())
}

/// `VICTORY_UMA_POOL_OPEN_MB` (256): bytes of sections open at once.
pub(crate) fn open_limit() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| megabytes("VICTORY_UMA_POOL_OPEN_MB").unwrap_or(256).saturating_mul(MIB))
}

/// `VICTORY_UMA_POOL_COMMIT_MB` (8192): bytes of system commit slabs may
/// take, made committed before the title touches them.
pub(crate) fn commit_limit() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| megabytes("VICTORY_UMA_POOL_COMMIT_MB").unwrap_or(8192).saturating_mul(MIB))
}

fn total_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}

/// Whether a PC of `total` bytes may have the pool, given whether both
/// budgets were set: `Err` says why not.
fn allowed(total: Option<u64>, both_given: bool) -> Result<(), String> {
    match total {
        Some(total) if total <= SMALL_PC && !both_given => Err(format!(
            "this PC has {} MB of memory (16 GB or less): set both VICTORY_UMA_POOL_OPEN_MB and VICTORY_UMA_POOL_COMMIT_MB to use it",
            total >> 20
        )),
        _ => Ok(()),
    }
}

/// `VICTORY_UMA_POOL=1` (off): the title's physical pages in committed slabs
/// the card can open. Read once (by the runtime, at the title's first
/// allocation of physical pages). Refused, with a line saying why, on a PC
/// with 16 GB or less unless both budgets are given: every slab is charged to
/// the system commit when it is made, and every opened one to the memory
/// the card shares.
pub fn uma_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::switch::on("VICTORY_UMA_POOL") {
            return false;
        }
        let given = std::env::var_os("VICTORY_UMA_POOL_OPEN_MB").is_some() && std::env::var_os("VICTORY_UMA_POOL_COMMIT_MB").is_some();
        let total = total_ram();
        if let Err(why) = allowed(total, given) {
            tracing::warn!("VICTORY_UMA_POOL refused: {why}; the page pool is made reserved, as before");
            return false;
        }
        tracing::info!(
            open_mb = open_limit() >> 20,
            commit_mb = commit_limit() >> 20,
            ram_mb = total.unwrap_or(0) >> 20,
            "VICTORY_UMA_POOL: the page pool in committed 64 MiB slabs the card can open"
        );
        true
    })
}

/// `VICTORY_UMA=1` (off): what the card reads of title memory is bound over
/// it where that is safe (`crate::host` `uma`): constant buffers over the
/// committed slabs (with [`uma_pool`]). Read once.
pub(crate) fn uma() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_UMA"))
}

/// System commit taken by committed slabs now (bytes).
static COMMITTED: AtomicU64 = AtomicU64::new(0);

/// One slab's system commit, taken before the section is made and given
/// back when the last owner of the section lets go: the runtime's section
/// ([`PoolCommit::attach`], until [`closed`]) and every heap the card opened
/// on it ([`PoolBuffer`]).
pub struct PoolCommit(u64);

impl PoolCommit {
    /// Room for `bytes` of a committed slab under [`commit_limit`], if there
    /// is any; `None`: the slab is to be made reserved.
    pub fn reserve(bytes: u64) -> Option<PoolCommit> {
        let limit = commit_limit();
        COMMITTED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |now| now.checked_add(bytes).filter(|&n| n <= limit)).ok()?;
        STATS[Stat::Committed as usize].fetch_add(1, Ordering::Relaxed);
        Some(PoolCommit(bytes))
    }

    /// The charge belongs to `section` (its handle) from now on.
    pub fn attach(self, section: usize) {
        let mut charges = CHARGES.lock().unwrap_or_else(|e| e.into_inner());
        charges.retain(|c| c.0 != section);
        charges.push((section, Arc::new(self)));
    }
}

impl Drop for PoolCommit {
    fn drop(&mut self) {
        COMMITTED.fetch_sub(self.0, Ordering::Relaxed);
        STATS[Stat::Committed as usize].fetch_sub(1, Ordering::Relaxed);
    }
}

/// The runtime made a slab reserved after all (no room in the budget, or the
/// host refused to commit it).
pub fn uma_pool_reserved_slab() {
    STATS[Stat::ReservedSlabs as usize].fetch_add(1, Ordering::Relaxed);
}

/// Charges by section handle, while the runtime has the section.
static CHARGES: Mutex<Vec<(usize, Arc<PoolCommit>)>> = Mutex::new(Vec::new());

/// A heap opened on a whole committed section and a buffer placed over all
/// of it. The section's commit stays charged while it lives.
pub(crate) struct PoolBuffer {
    pub(crate) buffer: ID3D12Resource,
    _heap: ID3D12Heap,
    _charge: Option<Arc<PoolCommit>>,
    pub(crate) bytes: u64,
    /// The host GPU address of the section's first byte.
    pub(crate) gpu: u64,
    /// When it was last given out (`crate::host::now_ms`).
    used: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is plain numbers.
unsafe impl Send for PoolBuffer {}
// SAFETY: as above.
unsafe impl Sync for PoolBuffer {}

impl Drop for PoolBuffer {
    fn drop(&mut self) {
        LIVE.fetch_sub(self.bytes, Ordering::Relaxed);
        STATS[Stat::OpenNow as usize].fetch_sub(1, Ordering::Relaxed);
    }
}

/// Bytes of sections open now.
static LIVE: AtomicU64 = AtomicU64::new(0);

/// The open slabs: section handle, the number it was registered under (a
/// handle's number can be given out again), the buffer.
static CACHE: Mutex<Vec<(usize, u64, Arc<PoolBuffer>)>> = Mutex::new(Vec::new());

/// One opening at a time (each takes milliseconds); finds in [`CACHE`] do
/// not wait for it.
static OPENING: Mutex<()> = Mutex::new(());

/// The number each section handle was last registered under.
static GENERATION: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

fn generation(section: usize) -> Option<u64> {
    GENERATION.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&section).copied()
}

/// The runtime made `section` (`crate::inplace::title_memory_section`).
pub(super) fn registered(section: usize) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    GENERATION.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(section, n);
    // An older section under the same number: its heap is no longer found.
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).retain(|c| c.0 != section);
}

/// The runtime closed `section`: it is not opened again, the opened heap is
/// no longer found (lists that hold it keep it), and the runtime's part of
/// the charge goes (`crate::inplace::title_memory_section_gone`).
pub(super) fn closed(section: usize) {
    if let Some(map) = GENERATION.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.remove(&section);
    }
    let gone: Vec<_> = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let at = cache.iter().position(|c| c.0 == section);
        at.map(|i| cache.swap_remove(i)).into_iter().collect()
    };
    let charge = {
        let mut charges = CHARGES.lock().unwrap_or_else(|e| e.into_inner());
        let at = charges.iter().position(|c| c.0 == section);
        at.map(|i| charges.swap_remove(i))
    };
    drop((gone, charge));
}

/// The counters of the memory line ([`line`]).
#[derive(Clone, Copy)]
enum Stat {
    /// Slabs made committed and still charged (now).
    Committed,
    /// Slabs made reserved for want of room or a refusal (since the start).
    ReservedSlabs,
    /// Slabs open now.
    OpenNow,
    /// Openings and their microseconds (since the start).
    Opened,
    OpenUs,
    /// Slabs let go for others (since the start).
    LetGo,
    /// Asks turned down since the last line: no view there, holes, views of
    /// more than one place, a reserved section, the budget, the host, a view
    /// in the runtime's books alone.
    NoView,
    Holes,
    Scattered,
    Reserved,
    OverBudget,
    Refused,
    Soft,
    /// Asks found open since the last line.
    Found,
    /// Constant buffers bound over a slab, and their bytes no longer copied,
    /// since the last line (`crate::host` `uma`).
    Constants,
    ConstantBytes,
    /// Bound constants copied on the CPU after all since the last line (a
    /// write of ours in the same submission came behind them), and their bytes.
    Undone,
    UndoneBytes,
    /// Our writes into title memory that waited for the card to finish
    /// reading it in place, and their microseconds, since the last line.
    Waits,
    WaitUs,
}

static STATS: [AtomicU64; 21] = [const { AtomicU64::new(0) }; 21];

pub(crate) fn count_constant(bytes: usize) {
    STATS[Stat::Constants as usize].fetch_add(1, Ordering::Relaxed);
    STATS[Stat::ConstantBytes as usize].fetch_add(bytes as u64, Ordering::Relaxed);
}

pub(crate) fn count_undone(bytes: usize) {
    STATS[Stat::Undone as usize].fetch_add(1, Ordering::Relaxed);
    STATS[Stat::UndoneBytes as usize].fetch_add(bytes as u64, Ordering::Relaxed);
}

pub(crate) fn count_wait(us: u64) {
    STATS[Stat::Waits as usize].fetch_add(1, Ordering::Relaxed);
    STATS[Stat::WaitUs as usize].fetch_add(us, Ordering::Relaxed);
}

fn turned_down<T>(why: Stat) -> Option<T> {
    STATS[why as usize].fetch_add(1, Ordering::Relaxed);
    None
}

/// Bumped whenever the title's views change (`crate::inplace`): what a
/// [`Memo`] knows holds while it stays the same.
static VIEWS_CHANGED: AtomicU64 = AtomicU64::new(1);

/// The views changed (with the views' table held for writing).
pub(super) fn changed() {
    VIEWS_CHANGED.fetch_add(1, Ordering::AcqRel);
}

/// The last view [`resolve_memo`] found, for the next ask: a submission's
/// constants lie mostly in one view of the title's ring, some 7,500 a frame,
/// and asking the tables each time would cost about what copying them does.
pub(crate) struct Memo {
    version: u64,
    /// The view's addresses, and the slab's offset of its first byte.
    from: usize,
    to: usize,
    offset: u64,
    buffer: Arc<PoolBuffer>,
}

/// [`resolve_in`], answered from `memo` while the views are as they were when
/// it was made and `[at, at + len)` lies in its view (no lock taken then);
/// `memo` is made anew from each answer of the tables.
pub(crate) fn resolve_memo(device: &ID3D12Device, memo: &mut Option<Memo>, at: usize, len: usize) -> Option<(Arc<PoolBuffer>, u64)> {
    let version = VIEWS_CHANGED.load(Ordering::Acquire);
    if let Some(m) = memo
        && m.version == version
        && m.from <= at
        && at.checked_add(len).is_some_and(|end| end <= m.to)
    {
        STATS[Stat::Found as usize].fetch_add(1, Ordering::Relaxed);
        // (In use: not let go for another, [`room`].)
        m.buffer.used.store(crate::host::coarse_ms(), Ordering::Relaxed);
        return Some((m.buffer.clone(), m.offset + (at - m.from) as u64));
    }
    let (buffer, offset, (from, to)) = resolve_in(device, at, len)?;
    *memo = Some(Memo { version, from, to, offset: offset - (at - from) as u64, buffer: buffer.clone() });
    Some((buffer, offset))
}

/// Title memory `[at, at + len)` in an opened slab: the slab's buffer and
/// the offset of `at` in it, if all of it is one run of one committed
/// section and that section is open or can be opened within the budget;
/// `None` leaves the caller its copy, as before. What the offset names is
/// what the title showed at `at` when asked (a mapping call of the title's
/// meanwhile races with the answer as it raced with the CPU's copy at that
/// moment); the caller asks again at the next submission. Also the view
/// `at` is in (its first address and end).
fn resolve_in(device: &ID3D12Device, at: usize, len: usize) -> Option<(Arc<PoolBuffer>, u64, (usize, usize))> {
    if !uma_pool() || len == 0 || at.checked_add(len).is_none() {
        return None;
    }
    // A view in the runtime's books alone: not opened before it is real.
    if !crate::watch::soft_runs(at, len).is_empty() {
        return turned_down(Stat::Soft);
    }
    let (section, offset, size, view) = {
        let v = views();
        let (section, offset) = match cover_in(&v.views, at, len) {
            Cover::Run(section, offset) => (section, offset),
            Cover::None => return turned_down(Stat::NoView),
            Cover::Holes => return turned_down(Stat::Holes),
            Cover::Scattered => return turned_down(Stat::Scattered),
        };
        let Some(&(_, size, committed)) = v.sections.iter().find(|s| s.0 == section) else {
            return turned_down(Stat::NoView);
        };
        if !committed {
            return turned_down(Stat::Reserved);
        }
        // The view `at` is in (a run may go on into the next one: the memo
        // keeps to the first).
        let view = v.views.range(..=at).next_back().map_or((at, at + len), |(&base, view)| (base, base + view.0));
        (section, offset, size, view)
    };
    if offset.checked_add(len as u64)? > size {
        return turned_down(Stat::Scattered);
    }
    let generation = generation(section)?;
    let find = || {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.iter().find(|c| c.0 == section && c.1 == generation).map(|c| c.2.clone())
    };
    let now = crate::host::now_ms();
    if let Some(buffer) = find() {
        buffer.used.store(now, Ordering::Relaxed);
        STATS[Stat::Found as usize].fetch_add(1, Ordering::Relaxed);
        return Some((buffer, offset, view));
    }
    let _opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(buffer) = find() {
        buffer.used.store(now, Ordering::Relaxed);
        STATS[Stat::Found as usize].fetch_add(1, Ordering::Relaxed);
        return Some((buffer, offset, view));
    }
    if !room(size, now) {
        return turned_down(Stat::OverBudget);
    }
    // The number is the section's while the views' table is held: the
    // runtime tells of a section it closes under the same table's lock. A
    // copy of the handle of our own keeps the section through the opening.
    let own = {
        let v = views();
        if !v.sections.iter().any(|s| s.0 == section) || self::generation(section) != Some(generation) {
            LIVE.fetch_sub(size, Ordering::Relaxed);
            return None;
        }
        duplicate(section)
    };
    let Some(own) = own else {
        LIVE.fetch_sub(size, Ordering::Relaxed);
        return turned_down(Stat::Refused);
    };
    let started = std::time::Instant::now();
    let made = open(device, From::Section(own)).and_then(|heap| place(device, &heap, 0, size).map(|buffer| (heap, buffer)));
    // SAFETY: our own copy of the handle; the heap holds the section itself.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(own as _) };
    STATS[Stat::Opened as usize].fetch_add(1, Ordering::Relaxed);
    STATS[Stat::OpenUs as usize].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    let (heap, buffer) = match made {
        Ok(made) => made,
        Err(e) => {
            LIVE.fetch_sub(size, Ordering::Relaxed);
            if STATS[Stat::Refused as usize].fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(error = %e, mb = size >> 20, "VICTORY_UMA_POOL: a committed slab could not be opened as a heap");
            }
            return None;
        }
    };
    crate::host::name(&buffer, || format!("title memory: a slab of {} MiB of physical pages, opened", size >> 20));
    STATS[Stat::OpenNow as usize].fetch_add(1, Ordering::Relaxed);
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let charge = CHARGES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|c| c.0 == section).map(|c| c.1.clone());
    let buffer = Arc::new(PoolBuffer { buffer, _heap: heap, _charge: charge, bytes: size, gpu, used: AtomicU64::new(now) });
    // The section may have gone meanwhile: then what was opened is of it,
    // not of what the address shows now.
    if self::generation(section) != Some(generation) {
        return None;
    }
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).push((section, generation, buffer.clone()));
    Some((buffer, offset, view))
}

/// Takes `size` bytes of [`open_limit`] ([`LIVE`]), letting go of slabs no
/// one holds that were not used for [`IDLE_MS`]; whether there was room.
fn room(size: u64, now: u64) -> bool {
    let limit = open_limit();
    if size > limit {
        return false;
    }
    loop {
        if LIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |live| live.checked_add(size).filter(|&n| n <= limit)).is_ok() {
            return true;
        }
        let victim = {
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let at = cache
                .iter()
                .position(|c| Arc::strong_count(&c.2) == 1 && now.saturating_sub(c.2.used.load(Ordering::Relaxed)) >= IDLE_MS);
            at.map(|i| cache.swap_remove(i))
        };
        // (Dropped here, out of the lock: its heap goes.)
        if victim.is_none() {
            return false;
        }
        STATS[Stat::LetGo as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// A handle of our own to `section`, the runtime's (the caller holds the
/// views' table, or the title's views of the section).
pub(super) fn duplicate(section: usize) -> Option<usize> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut own = std::ptr::null_mut();
    // SAFETY: a live handle of the process (the caller holds the table that
    // says so); the copy is ours.
    let ok = unsafe { DuplicateHandle(GetCurrentProcess(), section as _, GetCurrentProcess(), &mut own, 0, 0, DUPLICATE_SAME_ACCESS) } != 0;
    (ok && !own.is_null()).then_some(own as usize)
}

/// The memory line of the pool, on the frame-rate line's beat
/// (`crate::host` `split_line`): what is committed and charged, what is
/// open, what was turned down and what the bindings saved. Said only with
/// [`uma_pool`] on.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    if !uma_pool() {
        return;
    }
    let now = |s: Stat| STATS[s as usize].load(Ordering::Relaxed);
    let since = |s: Stat| STATS[s as usize].swap(0, Ordering::Relaxed);
    let opened = now(Stat::Opened);
    tracing::info!(
        "title memory in committed slabs (VICTORY_UMA_POOL; VICTORY_UMA {}): {} slabs committed, {} MB charged to the system commit of {} MB allowed, {} slabs \
         made reserved; {} slabs open ({} MB of {} MB allowed), opened {} times ({:.1} ms each), {} let go for others; per frame {:.1} found open, turned down \
         {:.1} outside views, {:.1} with holes, {:.1} over several places, {:.1} reserved, {:.1} over the budget, {:.1} refused by the host, {:.1} in the books \
         alone; constant buffers bound over slabs {:.1} a frame, {:.1} KB a frame no longer copied, {:.1} copied after all; {:.1} writes of ours waited for the \
         card's reads ({:.2} ms)",
        uma(),
        now(Stat::Committed),
        COMMITTED.load(Ordering::Relaxed) >> 20,
        commit_limit() >> 20,
        now(Stat::ReservedSlabs),
        now(Stat::OpenNow),
        LIVE.load(Ordering::Relaxed) >> 20,
        open_limit() >> 20,
        opened,
        now(Stat::OpenUs) as f64 / 1e3 / opened.max(1) as f64,
        now(Stat::LetGo),
        since(Stat::Found) as f64 / frames,
        since(Stat::NoView) as f64 / frames,
        since(Stat::Holes) as f64 / frames,
        since(Stat::Scattered) as f64 / frames,
        since(Stat::Reserved) as f64 / frames,
        since(Stat::OverBudget) as f64 / frames,
        since(Stat::Refused) as f64 / frames,
        since(Stat::Soft) as f64 / frames,
        since(Stat::Constants) as f64 / frames,
        since(Stat::ConstantBytes).saturating_sub(since(Stat::UndoneBytes)) as f64 / 1024.0 / frames,
        since(Stat::Undone) as f64 / frames,
        since(Stat::Waits) as f64 / frames,
        since(Stat::WaitUs) as f64 / 1e3 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16 GB or less needs both budgets; more does not; an unknown size is
    /// let through (the refusal is for what is known to be small).
    #[test]
    fn a_small_pc_needs_both_budgets() {
        let sixteen = 16_u64 * 1000 * 1000 * 1000;
        assert!(allowed(Some(sixteen), false).is_err());
        assert!(allowed(Some(16 << 30), false).is_err());
        assert!(allowed(Some(16 << 30), true).is_ok());
        assert!(allowed(Some(32 << 30), false).is_ok());
        assert!(allowed(None, false).is_ok());
    }

    /// A charge is taken within the budget only, and given back when the
    /// last owner lets go.
    #[test]
    fn a_charge_stays_until_its_last_owner_goes() {
        let before = COMMITTED.load(Ordering::Relaxed);
        let Some(charge) = PoolCommit::reserve(64 << 20) else {
            // (A budget of less than one slab in this test's environment.)
            return;
        };
        assert_eq!(COMMITTED.load(Ordering::Relaxed), before + (64 << 20));
        assert!(PoolCommit::reserve(u64::MAX / 2).is_none());
        charge.attach(0x5eed);
        let held = CHARGES.lock().unwrap().iter().find(|c| c.0 == 0x5eed).map(|c| c.1.clone()).unwrap();
        closed(0x5eed);
        assert_eq!(COMMITTED.load(Ordering::Relaxed), before + (64 << 20), "a heap still holds the section");
        drop(held);
        assert_eq!(COMMITTED.load(Ordering::Relaxed), before);
    }
}
