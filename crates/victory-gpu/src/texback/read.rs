//! Copies back only for textures the title's CPU reads
//! (`VICTORY_TEXTURE_BACK_READ=1`; off by default; `crate::asked!`, so
//! `VICTORY_AB` can flip it while the title runs).
//!
//! Textures are copied back by kind ([`super`]): every texture of the four
//! water kinds a list's shaders write, about 18 a frame at the test spot,
//! each a copy into a read-back buffer at the list's close, a landing and a
//! tiling into title memory on the writer thread (0.7 ms of landing and
//! 1.6-2.0 ms of writing a frame). Of those the title reads some (the
//! ocean's height and displacement maps: boats float on them); the census
//! (`census.rs`) names them all.
//!
//! With the switch, the title's reads are watched: after a copy lands, its
//! texture's title pages get a one-shot guard (`PAGE_GUARD`), and an access
//! to one of them marks the texture read ([`on_guard`]). A texture with no
//! read seen for [`QUIET_FRAMES`] frames is no longer copied back: no copy
//! at the list's close, no landing, no writing (`Target::new` gives no
//! target). Every [`PROBE_MS`] it is copied back once (a probe), and the
//! landing arms the guard again.
//!
//! Why nothing the CPU reads goes stale for longer than one probe interval:
//! a texture is passed over only while its guard is armed (it was armed by
//! the landing [`ARM_AFTER`] frames after its last read seen, before the
//! texture went quiet, and nothing but a probe's landing or an access takes
//! it off while it is passed over). The first read of a passed-over texture
//! hits the guard, which marks it read: its next list copies it back again,
//! and every list after it while it is read. That first read sees the copy
//! of the last landing, at most one probe interval (plus the frame a copy
//! takes to land) old; reads after it see copies as fresh as without the
//! switch.
//!
//! Where the guard can go, and why it does not fight the rest: only on
//! memory that is private, committed, read-write and one run of alike pages
//! (`VirtualQuery`) all through the texture, with the safe copies on. That
//! is the title's write-watched memory, whose protection the guards
//! (`crate::watch`) never change (they guard views), so no read-only block
//! of theirs is opened or shut by this, and no view's other addresses are
//! missed (a private page has none). The handler takes no lock, waits for
//! nothing and changes no protection: it notes the frame and lets the access
//! go on (Windows took the guard off that page). It runs ahead of the
//! watch's handler, so our own safe copies that touch a guarded page go on
//! too; they count as reads (the texture stays copied back: cautious). The
//! writer takes the guard off before it reads and writes the texture's
//! memory (its own read of the bytes the subresources do not cover must not
//! count), and puts it back after. An access counts once a page: a texture
//! read every frame costs a few faults every [`ARM_AFTER`] frames.
//!
//! What remains (by reasoning, not run): a kernel call that reads or writes
//! a guarded page (the title's `WriteFile` from it, our kernel writes of
//! what shaders wrote with `VICTORY_DIRECT_WRITES` if a buffer lies over the
//! texture) fails once instead of faulting, and takes the guard off without
//! a read seen. A title that reads the texture only through such calls would
//! see it a probe interval old. The ocean's height map is read by the
//! title's physics: boats float on what it last saw. If physics reads it
//! only while a boat is near (and no read comes for a second or two), the
//! first frame a boat comes near reads waves up to a probe interval old;
//! from the next copy on they are fresh. A title that changes the
//! protection of the memory itself drops the guard (a probe interval then,
//! as above) or has it changed back to read-write by the next arming (seen
//! at the arming: the old protection is put back and the texture is left
//! alone from then on).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// `VICTORY_TEXTURE_BACK_READ=1`: textures no read was seen of are not
/// copied back.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_TEXTURE_BACK_READ")
}

/// Frames with no read seen after which a texture is passed over.
const QUIET_FRAMES: u64 = 60;
/// Frames after a read seen before a landing arms the guard again.
const ARM_AFTER: u64 = QUIET_FRAMES / 2;
/// Milliseconds between two probes of a passed-over texture.
const PROBE_MS: u64 = 2000;
/// Textures watched at most; the rest are copied back as before.
const SLOTS: usize = 64;

/// Whether a slot's memory may carry the guard ([`fits`]).
const UNKNOWN: u8 = 0;
const FITS: u8 = 1;
const UNFIT: u8 = 2;

/// One texture's memory: never let go (the handler reads the table without
/// a lock; a guard may stay on pages of a range after its texture went).
struct Slot {
    /// `[start, end)`; `start` 0: free. `end` is stored first, `start`
    /// last.
    start: AtomicUsize,
    end: AtomicUsize,
    /// The frame of the last read seen (or of the slot's making).
    read: AtomicU64,
    /// Whether pages of it may carry our guard.
    armed: AtomicBool,
    /// [`UNKNOWN`], [`FITS`], [`UNFIT`].
    fit: AtomicU8,
    /// When it was last probed (milliseconds, `crate::host::now_ms`).
    probed: AtomicU64,
    /// The frame (plus one) it was last counted in.
    #[cfg(feature = "diagnostics")]
    counted: AtomicU64,
}

static TABLE: [Slot; SLOTS] = [const {
    Slot {
        start: AtomicUsize::new(0),
        end: AtomicUsize::new(0),
        read: AtomicU64::new(0),
        armed: AtomicBool::new(false),
        fit: AtomicU8::new(UNKNOWN),
        probed: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        counted: AtomicU64::new(0),
    }
}; SLOTS];

/// Slots made (under this lock), and by title texture the slot of its
/// memory, so that the dispatches after the first in a list are answered
/// without its layout.
struct Book {
    made: usize,
    owners: HashMap<usize, usize>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

/// Since the last frame line: textures counted kept, passed over and probed
/// (once a frame each); reads seen of the title's and of our own copies;
/// guards armed; textures whose memory cannot carry the guard; textures
/// past the table.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
#[cfg(feature = "diagnostics")]
const KEPT: usize = 0;
#[cfg(feature = "diagnostics")]
const SKIPPED: usize = 1;
#[cfg(feature = "diagnostics")]
const PROBED: usize = 2;
#[cfg(feature = "diagnostics")]
const READS: usize = 3;
#[cfg(feature = "diagnostics")]
const OWN_READS: usize = 4;
#[cfg(feature = "diagnostics")]
const ARMED: usize = 5;
#[cfg(feature = "diagnostics")]
const UNFIT_SEEN: usize = 6;
#[cfg(feature = "diagnostics")]
const FULL: usize = 7;

#[cfg(feature = "diagnostics")]
fn counted(what: usize) {
    COUNTS[what].fetch_add(1, Ordering::Relaxed);
}

/// What was decided of a texture, counted once a frame per slot.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decided {
    Kept,
    Skipped,
    Probed,
}

/// For title texture `owner`, if a slot is known for it: whether a list
/// that wrote it copies it back. `None`: not known (or the switch is off);
/// [`keep`] decides.
pub(super) fn decided(owner: usize) -> Option<bool> {
    if !on() {
        return None;
    }
    let slot = {
        let book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        *book.as_ref()?.owners.get(&owner)?
    };
    Some(decide(&TABLE[slot]))
}

/// Whether a list that wrote title texture `owner` at `[at, end)` copies it
/// back (true with the switch off, and for memory that cannot carry the
/// guard).
pub(super) fn keep(owner: usize, at: usize, end: usize) -> bool {
    if !on() {
        return true;
    }
    install();
    let Some(slot) = slot_for(owner, at, end) else {
        #[cfg(feature = "diagnostics")]
        counted(FULL);
        return true;
    };
    decide(&TABLE[slot])
}

/// [`keep`]'s answer for a slot.
fn decide(slot: &Slot) -> bool {
    if slot.fit.load(Ordering::Relaxed) == UNFIT {
        return true;
    }
    let frame = crate::frame::current();
    // (Passed over only while the guard is on: a read then is seen. Not on
    // yet, or taken off for a landing under way: copied back.)
    let quiet = frame.saturating_sub(slot.read.load(Ordering::Relaxed)) > QUIET_FRAMES;
    let decided = if !quiet || !slot.armed.load(Ordering::Relaxed) {
        Decided::Kept
    } else {
        let now = crate::host::now_ms();
        let probed = slot.probed.load(Ordering::Relaxed);
        if now.saturating_sub(probed) >= PROBE_MS
            && slot.probed.compare_exchange(probed, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            Decided::Probed
        } else {
            Decided::Skipped
        }
    };
    #[cfg(feature = "diagnostics")]
    if slot.counted.swap(frame + 1, Ordering::Relaxed) != frame + 1 || decided == Decided::Probed {
        counted(match decided {
            Decided::Kept => KEPT,
            Decided::Skipped => SKIPPED,
            Decided::Probed => PROBED,
        });
    }
    decided != Decided::Skipped
}

/// The slot of `[at, end)`, made if there is none (and room), noted for
/// `owner`.
fn slot_for(owner: usize, at: usize, end: usize) -> Option<usize> {
    let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let book = book.get_or_insert_with(|| Book { made: 0, owners: HashMap::new() });
    let found = (0..book.made).find(|&i| {
        TABLE[i].start.load(Ordering::Relaxed) == at && TABLE[i].end.load(Ordering::Relaxed) == end
    });
    let slot = match found {
        Some(i) => i,
        None if book.made < SLOTS => {
            let i = book.made;
            let s = &TABLE[i];
            // Read until shown otherwise: copied back as before for its
            // first frames.
            s.read.store(crate::frame::current(), Ordering::Relaxed);
            s.end.store(end, Ordering::Relaxed);
            s.start.store(at, Ordering::Release);
            book.made += 1;
            i
        }
        None => return None,
    };
    book.owners.insert(owner, slot);
    Some(slot)
}

/// The slots `[at, at + len)` overlaps.
fn overlapping(at: usize, len: usize) -> impl Iterator<Item = &'static Slot> {
    let end = at.saturating_add(len.max(1));
    TABLE.iter().filter(move |s| {
        let start = s.start.load(Ordering::Acquire);
        start != 0 && start < end && at < s.end.load(Ordering::Relaxed)
    })
}

/// Title texture `owner` was let go: its slot is no longer known by it.
pub(super) fn released(owner: usize) {
    // (Every texture the title lets go comes here: no lock before a slot.)
    if TABLE[0].start.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some(book) = BOOK.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        book.owners.remove(&owner);
    }
}

/// The runtime mapped, unmapped or moved title memory `[at, at + len)`: the
/// slots there are asked again whether they can carry the guard, and count
/// as read (copied back) until shown otherwise. Called with the runtime's
/// locks held: atomics alone.
pub(super) fn remapped(at: usize, len: usize) {
    if TABLE[0].start.load(Ordering::Relaxed) == 0 {
        return;
    }
    let frame = crate::frame::current();
    for slot in overlapping(at, len) {
        slot.fit.store(UNKNOWN, Ordering::Relaxed);
        slot.armed.store(false, Ordering::Relaxed);
        slot.read.store(frame, Ordering::Relaxed);
    }
}

/// Whether `[at, end)` can carry the guard: private, committed, read-write
/// memory, one run of alike pages all through, none of it guarded by the
/// watch, with the safe copies on (a copy of ours that touches a guarded
/// page then faults and goes on; the kernel's would fail).
fn fits(at: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    if !crate::safecopy::on() || crate::watch::guards_any(at, end - at) {
        return false;
    }
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size; any address may be asked.
    if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
        return false;
    }
    info.Type == MEM_PRIVATE
        && info.State == MEM_COMMIT
        && info.Protect == PAGE_READWRITE
        && info.BaseAddress as usize + info.RegionSize >= end
}

/// The slot to watch `[at, end)` with, if one is made for exactly it.
fn slot_at(at: usize, end: usize) -> Option<&'static Slot> {
    TABLE
        .iter()
        .find(|s| s.start.load(Ordering::Acquire) == at && s.end.load(Ordering::Relaxed) == end)
}

/// Before the writer reads and writes `[at, end)`: the guard taken off
/// (with the switch on or off: one may be left from before it went off).
/// The caller holds the lock against mapping changes.
pub(super) fn before_write(at: usize, end: usize) {
    let Some(slot) = slot_at(at, end) else { return };
    if slot.armed.swap(false, Ordering::Relaxed) {
        protect(at, end, false);
    }
}

/// After the writer wrote `[at, end)`: the guard put on, if the switch is on
/// and no read was seen in [`ARM_AFTER`] frames. The caller holds the lock
/// against mapping changes.
pub(super) fn after_write(at: usize, end: usize) {
    if !on() {
        return;
    }
    let Some(slot) = slot_at(at, end) else { return };
    if crate::frame::current().saturating_sub(slot.read.load(Ordering::Relaxed)) < ARM_AFTER {
        return;
    }
    match slot.fit.load(Ordering::Relaxed) {
        UNFIT => return,
        UNKNOWN => {
            let fit = fits(at, end);
            slot.fit.store(if fit { FITS } else { UNFIT }, Ordering::Relaxed);
            if !fit {
                #[cfg(feature = "diagnostics")]
                counted(UNFIT_SEEN);
                return;
            }
        }
        _ => {}
    }
    install();
    if protect(at, end, true) {
        slot.armed.store(true, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        counted(ARMED);
    } else {
        // Not read-write any more: left alone (copied back) from now on.
        slot.fit.store(UNFIT, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        counted(UNFIT_SEEN);
    }
}

/// Puts the guard on `[at, end)` (`guard`) or takes it off. Arming finds
/// the first page as it should be (read-write, guarded or not) or puts
/// back what it found and says no.
fn protect(at: usize, end: usize, guard: bool) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_GUARD, PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    let new = if guard { PAGE_READWRITE | PAGE_GUARD } else { PAGE_READWRITE };
    // SAFETY: memory the title committed read-write for this texture
    // ([`fits`]), its protection only, under the lock against mapping
    // changes.
    if unsafe { VirtualProtect(at as *const _, end - at, new, &mut old) } == 0 {
        return false;
    }
    if old & !PAGE_GUARD != PAGE_READWRITE {
        let mut again = 0;
        // SAFETY: as above: what was there put back.
        unsafe { VirtualProtect(at as *const _, end - at, old, &mut again) };
        return false;
    }
    true
}

/// Registers [`on_guard`] once, ahead of the watch's handler (which is
/// registered first, so this one goes in front of it).
fn install() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        crate::watch::install();
        // SAFETY: the handler reads atomics of ours and changes nothing else.
        unsafe { AddVectoredExceptionHandler(1, Some(on_guard)) };
    });
}

/// A guard of ours was touched: the slots there are marked read, and the
/// access goes on (Windows took the guard off the page). Any other guard
/// page is left to the other handlers.
unsafe extern "system" fn on_guard(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    use windows_sys::Win32::Foundation::STATUS_GUARD_PAGE_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH};
    // SAFETY: the system passes the exception being dispatched.
    let r = unsafe { &*(*info).ExceptionRecord };
    if r.ExceptionCode != STATUS_GUARD_PAGE_VIOLATION || r.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = r.ExceptionInformation[1];
    let frame = crate::frame::current();
    let mut ours = false;
    for slot in overlapping(at, 1) {
        slot.read.store(frame, Ordering::Relaxed);
        ours = true;
    }
    if !ours {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    #[cfg(feature = "diagnostics")]
    counted(if crate::safecopy::failing_exit(r.ExceptionAddress as usize).is_some() { OWN_READS } else { READS });
    EXCEPTION_CONTINUE_EXECUTION
}

/// For the frame line, with the switch on or anything counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [kept, skipped, probed, reads, own, armed, unfit, full] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1e-9));
    if !on() && kept + skipped + probed + reads + own + armed + unfit + full == 0.0 {
        return;
    }
    tracing::info!(
        "textures copied back by reads per frame (VICTORY_TEXTURE_BACK_READ {}): {kept:.1} kept, {skipped:.1} passed \
         over, {probed:.2} probed; reads seen {reads:.2} of the title's, {own:.2} of our copies; {armed:.2} guards armed; \
         {unfit:.2} textures whose memory cannot carry the guard, {full:.2} past the table of {SLOTS}",
        if on() { "on" } else { "off" },
    );
}
