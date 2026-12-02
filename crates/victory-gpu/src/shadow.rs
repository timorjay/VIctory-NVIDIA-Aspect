//! Host copies of title buffers (decision 0007, step 3 and "Copies of title
//! memory"). Title buffers are title memory, which the host GPU cannot
//! read, so a buffer a draw uses gets a persistent host buffer of its size
//! on first use (system memory shaders may also write), and the ranges each
//! submission reads (vertex, index and constant data, buffer views) are
//! brought up to date from title memory before it runs: the 64 KiB pages
//! the title wrote since they were last copied ([`crate::watch`]: write
//! watching, or read-only guards on physical-page views), all of it where
//! neither works. A title GPU address inside the buffer is the same offset
//! in its copy. Ranges shaders write go back to title memory after the
//! submission ([`Shadow::gpu_writes`]).
//!
//! shortcut: only the ranges draws are known to read are brought up to
//! date (vertex and index buffer views, constant buffers in tables, root
//! descriptors, buffer views in tables); buffers read through directly
//! indexed heaps keep what their first use copied.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

// The card's reads of copies in the PC's memory, counted.
#[cfg(feature = "diagnostics")]
pub(crate) mod bus;
pub(crate) mod checks;
// New windows made outside the windows' table's writer's lock
// (VICTORY_WINDOWS_OUTSIDE_LOCK, after SandBar-developer), and the waits there.
mod making;
mod memo;
// The ranges a copy took whole, with a memo of more than two
// (`VICTORY_RANGE_MEMO`, after Stas Darevskiy).
mod ranges;
pub(crate) mod rebar;
// Root views' vertex streams bounded at the next texture in use
// (VICTORY_STREAM_BOUND, after SandBar-developer).
pub(crate) mod streams;

/// A title buffer's host copy.
pub(crate) struct Shadow {
    /// Title memory's pages of 4 KiB (from the one `start` lies in on), a bit
    /// each, that what shaders wrote was put into since a refresh last looked
    /// at them ([`Shadow::take_landed`]); empty until then.
    landings: Mutex<Vec<u64>>,
    /// Whether any is.
    landing: std::sync::atomic::AtomicBool,
    /// The bytes of `buffer`, once asked.
    width: std::sync::OnceLock<u64>,
    pub(crate) buffer: ID3D12Resource,
    /// Where the copy's bytes are on the CPU: its mapping, or of a copy in
    /// the card's memory its CPU side. Title memory itself for a copy in
    /// place, and for a thin copy in the card's memory ([`card_thin_on`])
    /// until it has a CPU side. Set once more at most, when a thin copy's
    /// side is made ([`Shadow::card_side_made`]).
    data: std::sync::atomic::AtomicPtr<u8>,
    gpu: u64,
    /// Where the title buffer starts and how long it is.
    start: u64,
    len: u64,
    /// Per page of title memory from `start`'s on: the write-watch asking
    /// after which it was last copied (0: never). Changed under the write
    /// lock; looked at under the read lock with [`copied_shared`], else
    /// under the write lock too, as when it was a mutex.
    copied: RwLock<Vec<u64>>,
    /// Two ranges of title memory taken whole, the last one and the longest,
    /// and the asking after which each was ([`Shadow::copy_stale`]); with
    /// `VICTORY_RANGE_MEMO` more, in a memo ([`ranges`]). A page a range
    /// holds in part cannot say so in `copied`. Locked inside `copied`'s
    /// lock.
    ranged: Mutex<ranges::Ranged>,
    /// Counted up (from 1) before a range of `ranged` is dropped with no
    /// range kept holding it as late ([`checks::ranged_dropped`]), under
    /// `copied`'s exclusive lock, with `VICTORY_REFRESH_STAMPS`: a stamp that
    /// leaned on `ranged` holds while this is what it was ([`checks::Stamp`]).
    ranged_moved: AtomicU64,
    /// Whether the memory is write-watched: unknown, yes, no.
    watched: AtomicU8,
    /// Ranges shaders of a submission not yet copied back may be writing:
    /// title memory there is older than the copy.
    pending: Mutex<Vec<(usize, usize)>>,
    /// Whether `pending` may hold a range: set under its lock before a range
    /// is added, cleared under it when it is left empty. Refreshes and checks
    /// of a copy with nothing pending (nearly all) then take no lock (a port
    /// of Marvisak/VIctory pull request 2848, item 4).
    pending_any: std::sync::atomic::AtomicBool,
    /// With [`relay`]: how many submissions not yet copied back declared
    /// each range of `pending` ([`Flights`]). Locked inside `pending`'s
    /// lock.
    flights: Mutex<Flights>,
    /// The copy's bytes before the submission ran, for the ranges its
    /// shaders write (`pending`), each at its offset in the copy: what the
    /// GPU wrote differs. Room for the whole copy; only those ranges' bytes
    /// are set (and read).
    before: Mutex<Option<Vec<u8>>>,
    /// Held shared while pieces of the copy are landed (`crate::land`), each
    /// its own bytes of it on several threads, and alone while title bytes
    /// go in under shader writes ([`Shadow::merge_under_writes`]), which
    /// takes `before`'s lock too. Taken ahead of that one.
    merging: RwLock<()>,
    /// With snapshots kept ([`keeps`]): which 64 KiB pieces of the snapshot
    /// hold the copy's bytes as they are now, and whether the snapshot is
    /// counted in [`KEPT_BYTES`].
    kept: Mutex<(Vec<bool>, bool)>,
    /// When the copy was last asked for (`crate::host::moment`): a window
    /// outside buffers nothing asked for in a while, and nothing holds, is
    /// let go ([`let_go_idle`]).
    used: AtomicU64,
    /// The lowest and highest title address asked for in the copy (a
    /// window is 4 MiB whatever was asked: measured for the memory line).
    asked: [AtomicU64; 2],
    /// Asks for the copy that gave no length (root views: they read from
    /// their address to the copy's end, whatever lies there).
    unsized_asks: AtomicU64,
    /// Whether shaders were ever declared to write it.
    written: std::sync::atomic::AtomicBool,
    /// Whether what shaders wrote in it was ever left on the card
    /// (`crate::wc`): title memory does not hold it, so the copy is not let
    /// go ([`let_go_idle`]).
    left_on_card: std::sync::atomic::AtomicBool,
    /// What it found of the write-combined title memory (`crate::wc`).
    wc: crate::wc::Seen,
    /// A number no other copy has had. Its address is no name for a copy:
    /// one let go and another made may share it.
    id: u64,
    /// With [`cards`], for a big title buffer: `buffer` is in the card's
    /// own memory, and this is the rest of the copy.
    card: Option<Card>,
    /// A window of title memory outside buffers, not a title buffer's copy.
    window: bool,
    /// Of a copy with two sides: only the dwords the title changed go up,
    /// as with [`send_changed`] ([`by_address`]).
    changes_only: std::sync::atomic::AtomicBool,
    /// A window in card memory the CPU maps ([`window_mapped_for`]).
    mapped: bool,
    /// Of a copy in the card's memory whose card side lies in card memory the
    /// CPU maps ([`rebar`]): that side's map, which is only written, never
    /// read, on the CPU. Null otherwise.
    bar: *mut u8,
    /// With `crate::inplace`: not a copy at all. `buffer` is placed in a
    /// heap opened on the title memory itself, so shaders read and write
    /// the title's own bytes and nothing is copied either way. The heap,
    /// and the bytes from the buffer's first byte to `start` (the heap
    /// begins on a 64 KiB line; a title buffer need not).
    place: Option<(windows::Win32::Graphics::Direct3D12::ID3D12Heap, u64)>,
    /// What a look last found with nothing new, and when
    /// (`VICTORY_REFRESH_STAMPS`, [`checks::Stamp`]).
    stamp: checks::Stamp,
    /// Of a copy in the card's memory whose title memory is opened in place:
    /// its refreshes are done by the card (`crate::host::merge`,
    /// `VICTORY_CARD_MERGE`).
    merge: Option<Box<crate::host::merge::Side>>,
    /// Where the buffer shaders read lies, and the frames it was read in
    /// ([`bus`]).
    #[cfg(feature = "diagnostics")]
    bus: bus::Seen,
}

/// What a copy in the card's memory ([`cards`]) has beside the buffer
/// shaders see.
struct Card {
    /// The CPU's side, in the PC's memory: what `data` maps. Title memory
    /// is copied into it as into any copy, and what changed in it goes to
    /// the card's side before the next submission. Not made yet for a thin
    /// copy ([`card_thin_on`]).
    staging: std::sync::OnceLock<ID3D12Resource>,
    /// Whether the copy is thin ([`card_thin_on`]): it has no CPU side,
    /// `data` is title memory, and what goes up is taken from title memory.
    /// Cleared once, when the side is made ([`Shadow::card_side_made`]).
    thin: std::sync::atomic::AtomicBool,
    /// Held shared while a refresh of a thin copy takes title memory
    /// ([`Shadow::copy`]), alone while its CPU side is made.
    side: RwLock<()>,
    /// Whether shaders were ever declared to write it, by any way
    /// ([`Shadow::card_declared`]): for the memory line, and to make a thin
    /// copy's side.
    declared: std::sync::atomic::AtomicBool,
    /// Where its CPU side is counted in [`CARD_SIDES`]: 0 with the copies of
    /// title buffers [`lookup`] makes, 3 with the windows; not at all.
    counted: Option<usize>,
    /// The card side's bytes as they were when the submission's shaders
    /// started, in the card's memory too: made when shader writes are
    /// first declared for the copy, and compared with the card's side, on
    /// the card, after each submission that declares some.
    before: Mutex<Option<ID3D12Resource>>,
    /// Offsets of the copy whose bytes changed on the CPU's side and have
    /// not gone to the card's side yet.
    dirty: Mutex<Vec<(usize, usize)>>,
    /// With [`relay`]: the offsets that went from `dirty` to the card's
    /// side, each with the number of the send that took it
    /// ([`card_dirty`]), kept until a fetch sent after it has been merged.
    /// Locked inside `dirty`'s lock.
    sent: Mutex<SentRuns>,
    /// With `VICTORY_UNDER_MASKS` ([`crate::masked`]): the title's words
    /// under flights' writes by mask, not taken yet, and sent. Locked inside
    /// `dirty`'s lock.
    masks: Mutex<crate::masked::Masks>,
    /// With `VICTORY_SEND_FUSED` (`crate::host::send`): runs a refresh also
    /// wrote into the sends' arena, which hold the CPU side's bytes: from ->
    /// (to, the arena's generation, its memory, the offset in it). In order
    /// and apart.
    fused: Mutex<BTreeMap<usize, (usize, u64, u32, u64)>>,
    /// Whether something was put into `dirty` since it was last taken.
    /// Shared with the copy's entry in [`CARDED`], so that [`card_dirty`]
    /// can pass over a copy with nothing to go up without making it alive.
    touched: Arc<std::sync::atomic::AtomicBool>,
    /// The copy itself, set when it joins [`CARDED`]: a touch that sets
    /// `touched` puts it on [`TOUCHED`] ([`Card::touch`]).
    me: std::sync::OnceLock<std::sync::Weak<Shadow>>,
    /// The buffers' bytes (the title buffer's, rounded up to 64 KiB).
    size: u64,
}

impl Card {
    /// Counted in [`CARD_SIDES`] from `base` on (0: a title buffer's copy, 3:
    /// a window).
    fn counted_at(mut self, base: usize) -> Card {
        let which = if self.thin.load(Ordering::Relaxed) { 2 } else { 0 };
        CARD_SIDES[base + which].fetch_add(self.size, Ordering::Relaxed);
        self.counted = Some(base);
        self
    }

    /// The rest of a copy in the card's memory of `size` bytes, its CPU side
    /// `staging` (none: thin, [`card_thin_on`]).
    fn new(staging: Option<ID3D12Resource>, size: u64) -> Card {
        let thin = staging.is_none();
        Card {
            staging: staging.map_or_else(std::sync::OnceLock::new, std::sync::OnceLock::from),
            thin: std::sync::atomic::AtomicBool::new(thin),
            side: RwLock::new(()),
            declared: Default::default(),
            counted: None,
            before: Mutex::default(),
            dirty: Mutex::default(),
            sent: Mutex::default(),
            masks: Mutex::default(),
            fused: Mutex::default(),
            touched: Default::default(),
            me: std::sync::OnceLock::new(),
            size,
        }
    }

    /// Sets `touched` (under the lock of what was put in, as before); the
    /// first touch since the mark was last taken puts the copy on
    /// [`TOUCHED`], so that [`card_dirty`] visits it without walking every
    /// copy.
    fn touch(&self) {
        if !self.touched.swap(true, Ordering::AcqRel)
            && let Some(me) = self.me.get()
        {
            TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
        }
    }
}

/// The copies whose mark ([`Card::touched`]) was set since [`card_dirty`]
/// last took this list: a copy may be on it more than once, or with its
/// mark taken already (it is then passed over as before).
static TOUCHED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

/// Whether [`card_dirty`] visits only the copies on [`TOUCHED`] instead of
/// walking every copy in the card's memory (`VICTORY_CARD_TOUCHED_LIST`,
/// on; `=0`: the walk, as before; with `VICTORY_AB` naming it, on and off
/// while the title runs). A played session (30 Nov, 65 min from a new game,
/// RTX 5070) had 4.4 % of the title's submitting thread, the frame's wall,
/// in that walk (`Vec::retain` over some 3,700 copies a submission, a few
/// hundred touched in a frame). The same copies are asked the same way
/// either way: a copy is put on the list when its mark goes up, and the
/// walk, when it runs, empties the list, so turning the switch on again
/// misses nothing.
fn card_touched_list() -> bool {
    crate::toggled!("VICTORY_CARD_TOUCHED_LIST")
}

/// Whether the host copies of big title buffers are in the card's own
/// memory (on by default since run 75 showed it holds: the BVH skinning
/// list went from 50.5 to 4.5 ms on the card; `VICTORY_CARD_BUFFERS=0`
/// keeps every copy in the PC's memory, as before. Read when a copy is
/// made, so it takes a fresh start).
///
/// Every host copy was a buffer in the PC's memory that the card reads
/// and writes over the bus, so that our code can fill it and compare it.
/// The title's shaders read almost all their buffer data from a few big
/// title buffers (in the gameplay frame of run 69, 190-330 MB of distinct
/// ranges of the 174 MB heap per list against 0-13 MB elsewhere), and a
/// skinning dispatch of ONE group of 32 threads took 1.8 ms on the card
/// (run 70): the time of some 170 loads one after the other, not of the
/// arithmetic.
///
/// With the switch, a title buffer of [`card_limits`]' size or more has two
/// sides. Shaders see `Shadow::buffer`, in the card's memory. The CPU's
/// side (`Card::staging`, what `Shadow::data` maps) takes title memory as
/// before, and the ranges that changed in it are copied to the card's side
/// before each submission (`Host::card_before`). What shaders wrote is
/// found on the card: after the submission's lists a compute pass of ours
/// compares each declared range, by 64 KiB piece, with the card side's
/// bytes from before (`Card::before`), and only the pieces that differ are
/// fetched and merged into title memory, byte by byte as
/// [`Shadow::copy_back`] does (`Host::card_back`, [`Shadow::card_merge`]).
/// No snapshot is taken and nothing is compared on the CPU for such a copy.
///
/// What it assumes is what [`keeps`] assumes: shaders write a copy only in
/// ranges declared as written. A write outside them is seen by later
/// shaders, as before, and goes back to the title the next time a declared
/// range holds its piece (before: never).
pub(crate) fn cards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BUFFERS").is_none_or(|v| v != "0"))
}

/// Default `(min_mb, max_mb)` for [`card_limits`] chosen from the adapter's
/// local VRAM budget (`DXGI_QUERY_VIDEO_MEMORY_INFO.Budget`), in bytes.
///
/// - Unknown (`None`, e.g. WARP) or `<= 12 GiB` (8–12 GB cards, whose WDDM
///   budget is below 12 GiB): `(16, 512)` MiB, matching the 12 GB baseline.
/// - `> 12 GiB` and `< 20 GiB` (16 GB cards, whose WDDM budget is typically
///   ~13.5–15.2 GiB): `(4, 2048)` MiB.
/// - `>= 20 GiB` (24–32+ GB cards): `(1, (budget_mb / 4).min(8192))` MiB,
///   capping at 25% of local budget (at most 8 GiB) so "before" twins (up to 2x)
///   still leave headroom for textures and render targets.
fn default_card_limits_mb(local_vram_budget: Option<u64>) -> (u64, u64) {
    let Some(budget_bytes) = local_vram_budget else {
        return (16, 512);
    };
    let budget_mb = budget_bytes >> 20;
    const TWELVE_GIB_MB: u64 = 12 * 1024;
    const TWENTY_GIB_MB: u64 = 20 * 1024;
    if budget_mb <= TWELVE_GIB_MB {
        (16, 512)
    } else if budget_mb < TWENTY_GIB_MB {
        (4, 2048)
    } else {
        (1, (budget_mb / 4).min(8192))
    }
}

/// Whether the card room for title buffers and for windows is sized from
/// the card's budget when `VICTORY_CARD_BUFFERS_MB` / `VICTORY_CARD_WINDOWS_MB`
/// are unset (`VICTORY_CARD_ROOM_AUTO=1`; off by default). Read once: the
/// room is chosen once, before the first copy goes to the card.
///
/// Title buffers get [`auto_buffer_room_mb`] (18% of a budget of 12 GiB or
/// less, between 512 and 2,048 MiB; larger cards keep their tiers, which
/// are 2,048 MiB or more already), windows [`auto_window_room_mb`] (9% of
/// a budget of 8 GiB or more, at most 1,024 MiB). After
/// trustno1-coder/VIctory-NVIDIA 22035389, where an RTX 4070 SUPER (budget
/// 11,229 MB) kept 592 MB of buffer copies on the card at 512 and 5.7 GB in
/// the PC's memory, which its shaders read over the bus: the opening
/// cutscene's six heaviest compute passes took 42, 32, 27, 22, 19 and 19 ms
/// and the card was 97% busy at 3 fps. At 2,048 (1,979 MB on the card) the
/// three heaviest took 0.19, 0.25 and 0.41 ms, and with windows on the card
/// too (1,010 MB) gameplay ran at 21-25 fps (release build, logs of
/// 2026-11-26). Both still stop at a fifth of the budget free, as before.
fn card_room_auto() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_ROOM_AUTO"))
}

/// [`card_room_auto`]'s room for copies of title buffers, in MiB, from the
/// card's budget in bytes: 18% of a budget of 12 GiB or less, between 512
/// and 2,048; none (the tiers of [`default_card_limits_mb`]) above, or when
/// the budget is not known.
fn auto_buffer_room_mb(local_vram_budget: Option<u64>) -> Option<u64> {
    let mb = local_vram_budget? >> 20;
    (mb <= 12 * 1024).then(|| (mb * 18 / 100).clamp(512, 2048))
}

/// [`card_room_auto`]'s room for windows, in MiB, from the card's budget in
/// bytes: 9% of it, at most 1,024, from 8 GiB on; none below or when the
/// budget is not known.
fn auto_window_room_mb(local_vram_budget: Option<u64>) -> u64 {
    match local_vram_budget.map(|b| b >> 20) {
        Some(mb) if mb >= 8 * 1024 => (mb * 9 / 100).min(1024),
        _ => 0,
    }
}

/// Resolve `(min_bytes, max_bytes)` from the adapter's local VRAM budget and
/// optional explicit MiB overrides from `VICTORY_CARD_BUFFERS_MIN_MB` /
/// `VICTORY_CARD_BUFFERS_MB`.
fn resolve_card_limits(
    local_vram_budget: Option<u64>,
    min_mb_override: Option<u64>,
    max_mb_override: Option<u64>,
) -> (u64, u64) {
    const MIB: u64 = 1 << 20;
    let (default_min_mb, default_max_mb) = default_card_limits_mb(local_vram_budget);
    let min_bytes = min_mb_override.unwrap_or(default_min_mb).saturating_mul(MIB).max(MIB);
    let max_bytes = max_mb_override.unwrap_or(default_max_mb).saturating_mul(MIB);
    (min_bytes, max_bytes)
}

/// The smallest title buffer whose copy goes to the card's memory, and the
/// most bytes of such copies (their "before" twins not counted: a copy
/// shaders write takes its size twice), both in bytes:
/// `VICTORY_CARD_BUFFERS_MIN_MB` and `VICTORY_CARD_BUFFERS_MB`.
/// Defaults scale with the adapter's local VRAM budget (16 MiB / 512 MiB on
/// `<= 12 GiB` budgets, 4 MiB / 2048 MiB on 16 GB cards, 1 MiB / up to 8192 MiB
/// on `>= 20 GiB` budgets), and explicit env vars always override.
fn card_limits() -> (u64, u64) {
    static LIMITS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *LIMITS.get_or_init(|| {
        let env_mb = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let vram_budget = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let asked_max = env_mb("VICTORY_CARD_BUFFERS_MB");
        // Unset, with [`card_room_auto`]: 18% of the budget on cards of 12 GiB
        // and less.
        let auto_max = if asked_max.is_none() && card_room_auto() { auto_buffer_room_mb(vram_budget) } else { None };
        // Neither, with `VICTORY_SIZE_FROM_PC`: by the PC's size (`host::pc`).
        let pc_max = if asked_max.is_none() && !card_room_auto() { crate::host::pc::card_buffers_mb() } else { None };
        let (mut min_bytes, max_bytes) =
            resolve_card_limits(vram_budget, env_mb("VICTORY_CARD_BUFFERS_MIN_MB"), asked_max.or(auto_max).or(pc_max));
        if card_room_auto() {
            tracing::info!(
                "card room from the budget (VICTORY_CARD_ROOM_AUTO): title buffers {} MB ({}) of the card's budget of {}",
                max_bytes >> 20,
                if asked_max.is_some() { "VICTORY_CARD_BUFFERS_MB" } else if auto_max.is_some() { "18%" } else { "the default" },
                vram_budget.map_or("an unknown size".into(), |b| format!("{} MB", b >> 20)),
            );
        }
        // `VICTORY_CARD_BUFFERS_MIN_KB` (after fxceless c36971b2) says the
        // least size in KiB, so that it can go under 1 MiB: 64 is every title
        // buffer. Copies under 1 MiB are nearly all there are and few bytes;
        // in the PC's memory every load, store and atomic a shader does on
        // them crosses the bus.
        if let Some(kib) = std::env::var("VICTORY_CARD_BUFFERS_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok())
            && kib > 0
        {
            min_bytes = kib << 10;
        }
        if card_all() {
            min_bytes = 0;
        }
        tracing::info!(
            vram_budget_mb = vram_budget.map(|b| b >> 20),
            card_buffers_min_kb = min_bytes >> 10,
            card_buffers_max_mb = max_bytes >> 20,
            "card buffer limits"
        );
        (min_bytes, max_bytes)
    })
}

/// Bytes alive of copies' card sides, and of their "before" twins.
static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Bytes alive of the CPU sides of the copies in the card's memory that
/// [`lookup`] makes for title buffers: of copies no shader was ever declared
/// to write, of copies shaders were declared to write, and the bytes thin
/// copies keep no side for ([`card_thin_on`]); then the same of windows of
/// title memory outside buffers ([`window_card_most`]).
static CARD_SIDES: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Of thin copies ([`card_thin_on`]), since the last memory line: bytes their
/// refreshes put into the sends' arena, bytes the sends read out of title
/// memory for want of an arena note; and since the start, sides made.
pub(crate) static THIN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`CARD_SIDES`], for the memory line: what [`card_thin_on`] would leave out
/// is the first number (it leaves it out while no shader is declared to
/// write a copy), what it left out the third.
pub(crate) fn card_sides_bytes() -> [u64; 6] {
    CARD_SIDES.each_ref().map(|b| b.load(Ordering::Relaxed))
}

/// Whether a copy in the card's memory of a title buffer has no CPU side
/// while no shader is declared to write it (`VICTORY_CARD_THIN=1`; off by
/// default). XCL keeps no host copy of what it mirrors on the card (its
/// sparse windows compare hashes of 64-byte chunks of title memory, not the
/// bytes); this is the part of that which fits this design.
///
/// What the CPU side is for, of a copy nobody declared a write for: the
/// refresh copies the pages the title wrote into it ([`Shadow::copy`]: whole,
/// since `VICTORY_SEND_CHANGED` is off), and the sends copy the same bytes
/// out of it again into the submission's memory (`crate::host::send::take`,
/// by the copy engine). It is compared with nothing: the card's compare and
/// merge, the landings and the masks are all of ranges shaders write. So a
/// thin copy's refresh copies the pages straight out of title memory into
/// the sends' arena (`crate::host::send::fused_room`), on the same helper
/// threads, and the send takes them from there; nothing else changes. One
/// copy of every sent byte fewer, and the side's memory, the size of the card
/// side, is not taken: the memory line's "CPU sides" figure says how much
/// that is.
///
/// When shaders are first declared to write a thin copy (a dispatch's view,
/// a range they pick, a copy in a list, the structure builder's stores:
/// [`Shadow::card_declared`]) it gets its side as any copy has it, filled
/// from title memory, and all of it goes up once more with the next
/// submission's sends. Every such declaration comes before the sends of the
/// submission whose shaders write are taken (`Host::card_before`), so the
/// card's side and the CPU's are the same bytes when those shaders start, as
/// the compare and the merge after them assume. From then on it is an
/// ordinary copy.
///
/// Off unless every other reader of CPU sides is off: `VICTORY_SEND_OWN`
/// on, `VICTORY_CARD_RECORD_SEND`, `VICTORY_CARD_MERGE`, `VICTORY_SEND_CHANGED`
/// and the refresh checks off. What a send of a thin copy finds no arena
/// note for (a resend, a run the arena had no room for) is read out of title
/// memory by the submitting thread, by the fault-safe copy. Not run in the
/// title: to be checked there against the switch off with captures, the
/// memory line and the frame times (`scripts/ab.ps1`).
pub(crate) fn card_thin_on() -> bool {
    card_thin_mode() != 0
}

/// [`card_thin_on`] for copies of title buffers ([`lookup`]).
fn card_thin_buffers() -> bool {
    card_thin_mode() & 1 != 0
}

/// [`card_thin_on`] for windows of title memory outside buffers that go to
/// the card's memory ([`window_card_most`]): no shader writes them, so the
/// card holds the title's memory and the PC holds no second copy of it.
fn card_thin_windows() -> bool {
    card_thin_mode() & 2 != 0
}

/// `VICTORY_CARD_THIN`: `1` both kinds (bits 1 and 2), `buffers` the title
/// buffers' copies alone, `windows` the windows alone; anything else none.
fn card_thin_mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("VICTORY_CARD_THIN").ok().as_deref().map(str::trim) {
            Some("1") => 3,
            Some("buffers") => 1,
            Some("windows") => 2,
            _ => return 0,
        };
        let allowed = crate::host::thin_allowed() && !send_changed()
            && !std::env::var_os("VICTORY_REFRESH_CHECK").is_some_and(|v| v == "1");
        if allowed {
            tracing::info!(
                buffers = mode & 1 != 0,
                windows = mode & 2 != 0,
                "copies in the card's memory have no CPU side while no shader is declared to write them (VICTORY_CARD_THIN)"
            );
        } else {
            tracing::warn!(
                "VICTORY_CARD_THIN is set and left off: it needs VICTORY_SEND_OWN on, and VICTORY_CARD_RECORD_SEND, \
                 VICTORY_CARD_MERGE, VICTORY_SEND_CHANGED and the refresh checks off"
            );
        }
        if allowed { mode } else { 0 }
    })
}

/// Whether the texture queue leaves room on the card for the card copies
/// of title buffers that are not made yet
/// (`VICTORY_CARD_ROOM_FOR_BUFFERS=1`; off by default).
///
/// The copies are made in one burst when the world loads (run 189: 94 of
/// its 95 within two seconds, right before the first world frame), and
/// [`card_for`] makes one only while the card is under eight tenths of its
/// budget. That held as long as the textures picked by index filled the
/// card after the burst. Since the texture queue keeps packed neighbours
/// (52b8060) it fills the card while the world loads: 85% and more at the
/// burst in runs 190 to 192, so one copy of 95 was made, the CPU looked
/// for shader writes in 600 to 720 MB a frame where it had been 30, and
/// the frame went from about 240 to 370-470 ms.
///
/// With the switch, the texture queue's rule (`resource::room`) counts the
/// part of [`card_limits`]' second number that no copy has taken yet as
/// used, and a copy may be made up to nine tenths of the budget: the room
/// it takes was kept for it. After the burst what is kept is what the
/// burst left of the limit (87 MB of 1,024 in run 189).
///
/// On by default from the build after run 199
/// (`VICTORY_CARD_ROOM_FOR_BUFFERS=0`: off, as before). Run 193 had it on and still made 31 copies of 95: the copies
/// and the world's render targets (+1,603 MB) arrive in the same first
/// world frame and raced for the 448 MB left under the line, and a copy
/// turned down is not asked for again (`lookup` asks once), while its room
/// went on being kept (616 MB to the end of the run). So now: the texture
/// queue also keeps room for the targets (`resource::targets_room_kept`),
/// a copy is made up to 97 hundredths of the budget (its room was kept),
/// and the room of a copy turned down is given up ([`CARD_REFUSED`]).
fn card_room_kept_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ROOM_FOR_BUFFERS").is_none_or(|v| v != "0"))
}

/// Title buffers big enough for a copy in the card's memory that were
/// turned down for want of room, since the start, and their bytes: their
/// copies stay in the PC's memory for as long as the title keeps the
/// buffers, so no room is kept for them any more.
static CARD_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The bytes of the card's memory the texture queue leaves free for card
/// copies of title buffers not made yet ([`card_room_kept_on`]): 0 with
/// the switch off or without card copies. With [`window_room_kept_on`], and
/// the room of windows not made yet ([`window_room_kept`]).
pub(crate) fn card_room_kept() -> u64 {
    let windows = window_room_kept();
    if !card_room_kept_on() || !cards() {
        return windows;
    }
    // Not more than such copies came to in any session, whatever they may
    // come to: on a card of 24 GB a quarter of its budget was kept for them,
    // 5 GB that never came (941 MB in 97 copies after fifteen minutes), and
    // no texture was made any more with 5 GB of the card free (session
    // play-1125-0127: 1,453 passes refused, the ground and people black).
    const SEEN: u64 = 1 << 30;
    card_limits().1.min(SEEN).saturating_sub(CARD_BYTES[0].load(Ordering::Relaxed) + CARD_REFUSED[1].load(Ordering::Relaxed))
        + windows
}

/// The copies in the card's memory. With each, its card side's mark of
/// whether something is to go up ([`Card::touched`]): [`card_dirty`] looks
/// at that without making the copy alive.
#[allow(clippy::type_complexity)]
static CARDED: Mutex<Vec<(std::sync::Weak<Shadow>, Arc<std::sync::atomic::AtomicBool>)>> = Mutex::new(Vec::new());

/// `shadow`, which has a card side, among [`CARDED`].
fn card_joins(shadow: &Arc<Shadow>) {
    let Some(card) = shadow.card.as_ref() else {
        return;
    };
    // (Read before the first copy joins: then every copy is kept by start.)
    let by_start = send_find_armed();
    let _ = card.me.set(Arc::downgrade(shadow));
    CARDED.lock().unwrap_or_else(|e| e.into_inner()).push((Arc::downgrade(shadow), card.touched.clone()));
    // (Marked before it joined: on the list now.)
    if card.touched.load(Ordering::Acquire) {
        TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(shadow));
    }
    if by_start {
        let mut by = CARDED_BY_START.lock().unwrap_or_else(|e| e.into_inner());
        let (start, len) = (shadow.start as usize, shadow.len as usize);
        by.0.insert((start, shadow.id), (start + len, Arc::downgrade(shadow)));
        by.1 = by.1.max(len);
        if by.0.len() >= 2 * by.2.max(1024) {
            by.0.retain(|_, (_, weak)| weak.strong_count() > 0);
            by.2 = by.0.len();
        }
    }
}

thread_local! {
    /// While [`Shadow::refresh_on_cpu`] runs on this thread: refreshes copy on
    /// the CPU, also of copies merged on the card.
    static ON_CPU: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a landed page's echo check reads title memory once
/// ([`Shadow::take_landed`]; `VICTORY_ECHO_ONE_PASS=0`: into a buffer, then
/// compared, as before; also by `VICTORY_AB`).
fn echo_one_pass() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ECHO_ONE_PASS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ECHO_ONE_PASS").is_none_or(|v| v != "0"))
}

/// Whether [`card_dirty`] passes over the copies with nothing to go up by
/// their mark alone (`VICTORY_CARD_DIRTY_FLAGS`, on; `=0`: each copy is made
/// alive to be asked, as before). With every title buffer on the card that
/// is some 3,700 copies a submission, a few hundred of them with something
/// to go up in a frame. The mark is the same one the asking swaps, so a
/// copy whose CPU side changed is never passed over.
fn dirty_flags() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_DIRTY_FLAGS").is_none_or(|v| v != "0"))
}

/// Since the last frame line: bytes copied to card sides and the ranges
/// they were; pieces compared on the card, pieces fetched and their
/// bytes; the waits for the card the fetches added and their microseconds.
pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// [`CARD_STATS`], taken; then the copies in the card's memory, their
/// bytes and their "before" twins' bytes.
pub(crate) fn card_stats() -> [u64; 10] {
    let mut out = [0u64; 10];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(w, _)| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed)
        + rebar::BYTES.load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out
}

/// The bytes of the hashes kept on the card for a copy of `size` bytes: 16
/// for each 64 KiB piece (a copy that does not start on a piece boundary
/// has one piece more).
pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

/// A buffer of `size` bytes in the card's memory for a title buffer's
/// copy, if the copy is to be there: [`cards`] is on, the size is within
/// [`card_limits`] and below 1 GiB (the compare counts in 32 bits), and the
/// host has what it takes (`Host::card_ready`).
fn card_for(size: u64) -> Option<ID3D12Resource> {
    let there = card_room_for(size);
    if there.is_some() || !card_all() || size >= 1 << 30 {
        return there;
    }
    // Two sides all the same, the card's in the PC's memory.
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.shared_buffer(size)?;
    CARD_BYTES[0].fetch_add(size, Ordering::Relaxed);
    Some(buffer)
}

/// Whether every title buffer's copy has two sides, however small
/// (`VICTORY_CARD_ALL=1`; off by default).
///
/// A copy with one side, in the PC's memory, is what the card reads while
/// our refreshes write it: a submission that is prepared changes it under
/// the ones in the air ahead of it. The title's CPU does not write what they
/// still read, but its own buffer copies are done by us at preparing
/// (`crate::host::send` has the order of those right for copies with two
/// sides), and so are the bytes put in beside shaders' writes.
fn card_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ALL").is_some_and(|v| v == "1"))
}

/// [`card_for`] in the card's own memory.
fn card_room_for(size: u64) -> Option<ID3D12Resource> {
    if !cards() {
        return None;
    }
    let (least, most) = card_limits();
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // Only while the card has room: with this copy on it, a fifth of the
    // budget the system gives us must still be free. Copies are made when
    // the world loads, before the textures fill the card; the texture
    // queue's own rule (`resource::room`: nine tenths of the budget) counts
    // them, so the card's use stays where it was and the textures' share
    // shrinks by the copies' bytes, at most `card_limits`' second number.
    // (With `card_room_kept_on` the texture queue kept this copy's room
    // free, and the copy may go up to the queue's own line.)
    let hundredths = if card_room_kept_on() { 97 } else { 80 };
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 100 * hundredths
    {
        // Said, with the numbers it was decided by: run 193 made 31 copies
        // of 95 and no line named the others. The first 64, then every
        // 32nd.
        let n = CARD_REFUSED[0].fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = CARD_REFUSED[1].fetch_add(size, Ordering::Relaxed) + size;
        if n <= 64 || n.is_multiple_of(32) {
            tracing::info!(
                "no card copy for a title buffer of {} KiB: the card has {} MB in use of a budget of {} MB and a copy is made up to \
                 {} MB; the copies made hold {} MB of at most {} MB; {} buffers turned down so far ({} MB), frame {}",
                size >> 10,
                used >> 20,
                budget >> 20,
                (budget / 100 * hundredths) >> 20,
                CARD_BYTES[0].load(Ordering::Relaxed) >> 20,
                most >> 20,
                n,
                bytes >> 20,
                crate::frame::current()
            );
        }
        return None;
    }
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let buffer = host.uav_buffer(size);
    match &buffer {
        // Read and written by shaders every frame (`VICTORY_RESIDENCY_PRIORITY`).
        Some(b) => crate::priority::high(&host.device, b),
        None => {
            CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        }
    }
    buffer
}

/// The most bytes of windows outside buffers whose copies go to the card's
/// memory (`VICTORY_CARD_WINDOWS_MB`; 0, the default, none).
///
/// Windows are two thirds of the PC memory the card shares (run 104: 861
/// windows, 3,552 MB of 5,400), and every draw that takes vertices, indices
/// or constants from the title's own allocator reads them over the bus.
/// Shaders write none of them (run 91: "0.0 MB compared in 0 ranges of
/// windows"), so a window on the card needs only what a card copy has
/// already: the CPU's side takes title memory as before, and what changed
/// in it goes up before each submission. No hashes, no compare, no fetch,
/// unless a shader does declare a write to it one day.
///
/// A window goes to the card while there is room under this number and
/// while a fifth of the card's budget is free, as title buffers do
/// (`card_for`): textures keep their room, and once they have filled the
/// card later windows stay where they are. The CPU's side stays in the PC's
/// memory, so the memory shared with the card does not shrink by this
/// alone; what moves is what shaders read.
///
/// Unset, with [`card_room_auto`]: [`auto_window_room_mb`].
fn window_card_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_CARD_WINDOWS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        if asked.is_none() && card_room_auto() {
            let budget = host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
            let mb = auto_window_room_mb(budget);
            tracing::info!(
                "card room from the budget (VICTORY_CARD_ROOM_AUTO): windows {mb} MB (9%) of the card's budget of {}",
                budget.map_or("an unknown size".into(), |b| format!("{} MB", b >> 20)),
            );
            return mb << 20;
        }
        asked.unwrap_or(0) << 20
    })
}

/// Bytes alive of windows' card sides ([`window_card_most`]).
static WINDOW_CARD_BYTES: AtomicU64 = AtomicU64::new(0);

/// A buffer in the card's memory for a window of `size` bytes, if it is to
/// be there ([`window_card_most`]).
fn window_card_for(size: u64) -> Option<ID3D12Resource> {
    let there = window_room_for(size);
    if there.is_some() || !windows_own() || !cards() {
        return there;
    }
    // Two sides all the same, the card's in the PC's memory.
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.shared_buffer(size)?;
    WINDOW_CARD_BYTES.fetch_add(size, Ordering::Relaxed);
    Some(buffer)
}

/// A copy of title memory `[start, start + len)`, `size` bytes of buffers
/// (`window`: outside buffers), whose card side lies in card memory the CPU
/// maps and whose CPU side is in the PC's memory ([`rebar`]), if that is
/// asked for and there is room.
fn rebar_copy(start: u64, len: u64, size: u64, window: bool) -> Option<Shadow> {
    let (bar, at) = rebar::card_side(size)?;
    let Some((staging, data)) = host().and_then(|h| h.shared_buffer(size)) else {
        rebar::BYTES.fetch_sub(size, Ordering::Relaxed);
        return None;
    };
    let what = if window { "title memory" } else { "title buffer" };
    crate::host::name(&staging, || format!("{what} {start:#x}+{len:#x}"));
    crate::host::name(&bar, || format!("{what} {start:#x}+{len:#x} in card memory the CPU maps"));
    let card = Card::new(Some(staging), size);
    // SAFETY: a live buffer.
    let gpu = unsafe { bar.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(bar, data, gpu, start, len);
    shadow.window = window;
    shadow.card = Some(card);
    shadow.bar = at;
    Some(shadow)
}

/// The most bytes of windows outside buffers that lie in the card's memory
/// and are filled by the CPU through the bus (`VICTORY_WINDOWS_BAR_MB`; 0, the
/// default, none): one buffer (`D3D12_HEAP_TYPE_GPU_UPLOAD`), no CPU's side, no
/// copy to send and no list of changes, unlike [`window_card_most`]. The CPU
/// only writes them, as no shader is declared to write a window; if one were,
/// its snapshot and compare would read through the bus, right but slow. In a
/// captured frame the lists take 26 ms of the card instead of 29, the frame 32
/// instead of 36; filling them costs the CPU what it did.
///
/// Windows go there while a fifth of the card's budget is free, as with
/// [`window_room_for`], which this comes before.
///
/// Unset, on a PC whose memory the card shares is small
/// ([`crate::host::small_shared`]): 3,072 MiB (what `play-nvidia.ps1` set
/// under 24 GB of RAM, now for every launcher), at most a quarter of the
/// card's budget (8 GB cards also need room for frame generation).
/// `VICTORY_WINDOWS_BAR_MB=auto` sizes it that way on any PC, so that the
/// windows' RAM it saves (and what it costs the frame) can be measured where
/// the shared memory is not small.
fn window_mapped_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if let Some(&most) = MOST.get() {
        return most;
    }
    // (Asked before the device is made: not decided yet.)
    if host().is_none() {
        return 0;
    }
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_WINDOWS_BAR_MB").ok();
        let asked = asked.as_deref().map(str::trim);
        if let Some(mb) = asked.and_then(|v| v.parse::<u64>().ok()) {
            return mb << 20;
        }
        // `auto`: as on a PC whose shared memory is small, on any PC, to
        // measure what it gives where it is not the default (RAM-WORK).
        if asked != Some("auto") && !crate::host::small_shared() {
            return 0;
        }
        let card = host().and_then(|h| h.video_memory()).map_or(0, |[budget, ..]| budget);
        let most = (3072u64 << 20).min(card / 4);
        tracing::info!(most_mb = most >> 20, "windows of title memory in card memory the CPU maps, up to (VICTORY_WINDOWS_BAR_MB)");
        most
    })
}

/// Bytes alive of windows in card memory the CPU maps.
static WINDOW_MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);

/// A buffer for a window of `size` bytes in card memory the CPU maps, if it is
/// to be there ([`window_mapped_most`]).
fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let most = window_mapped_most();
    if most == 0 {
        return None;
    }
    let host = host()?;
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 10 * 8
    {
        return None;
    }
    if WINDOW_MAPPED_BYTES.fetch_add(size, Ordering::Relaxed) + size > most {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let made = host.mapped_card_buffer(size, true);
    if made.is_none() {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
    }
    made
}

/// Whether windows outside buffers have two sides too, so that submissions
/// in the air read the bytes they were prepared with (`VICTORY_WINDOWS_OWN=1`;
/// off by default: it takes the windows' bytes again, 3.3 GB in capture
/// replay2, and what changes in them under submissions in the air is what the
/// title's CPU writes, which it does not while they read it).
fn windows_own() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOWS_OWN").is_some_and(|v| v == "1"))
}

/// Whether the texture queue keeps the room of windows on the card
/// ([`window_card_most`]) that no window holds yet free for them, as it does
/// for title buffers' copies ([`card_room_kept_on`]), and a window goes to
/// the card up to 97 hundredths of the budget instead of eight tenths
/// (`VICTORY_CARD_WINDOWS_KEEP=1`; off by default; read once, as the
/// placement is: a window keeps the place it was made in).
///
/// Windows are made when first asked for and let go after idling (3,157 of
/// them, 14.7 GB, in the first ten minutes of the player's session of 1 Dec),
/// and in play the card's memory stays at its budget (10.86 GB of 10.99 that
/// session; 10,804-10,841 MB of 11,028 at the title buffers' refusals): past
/// the world's first frames a window finds no fifth of the budget free, so
/// `VICTORY_CARD_WINDOWS_MB` alone can place only what the loading makes, and
/// every window made after it is read over the bus. With this the
/// textures leave the windows' room free all session, at the cost of that
/// much less room for textures (`resource::room` and the texture sweep count
/// it as used, as they count the buffers' copies' room).
fn window_room_kept_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_CARD_WINDOWS_KEEP").is_some_and(|v| v == "1");
        if on {
            tracing::info!("the texture queue keeps the room of windows on the card free for them (VICTORY_CARD_WINDOWS_KEEP)");
        }
        on
    })
}

/// The bytes [`window_room_kept_on`] keeps: what [`window_card_most`] leaves
/// that windows on the card do not hold; 0 with the switch off.
fn window_room_kept() -> u64 {
    if !window_room_kept_on() || !cards() {
        return 0;
    }
    window_card_most().saturating_sub(WINDOW_CARD_BYTES.load(Ordering::Relaxed))
}

/// [`window_card_for`] in the card's own memory.
fn window_room_for(size: u64) -> Option<ID3D12Resource> {
    let most = window_card_most();
    if most == 0 || !cards() {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // (With [`window_room_kept_on`] the textures left this room free.)
    let hundredths = if window_room_kept_on() { 97 } else { 80 };
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 100 * hundredths
    {
        return None;
    }
    if WINDOW_CARD_BYTES.fetch_add(size, Ordering::Relaxed) + size > most {
        WINDOW_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let buffer = host.uav_buffer(size);
    match &buffer {
        // Read by draws every frame (`VICTORY_RESIDENCY_PRIORITY`).
        Some(b) => crate::priority::high(&host.device, b),
        None => {
            WINDOW_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
        }
    }
    buffer
}

/// A copy's offsets that [`card_dirty`] took, in order and joined: shared
/// with the copy's [`SentRuns`] with [`card_dirty_shared`].
pub(crate) type DirtyRanges = Arc<Vec<(usize, usize)>>;

/// What went up, by send: its number, and the offsets, in order and joined
/// (a refresh sends thousands of runs of a few words).
#[derive(Default)]
struct SentRuns(Vec<(u64, DirtyRanges)>);

impl SentRuns {
    #[cfg(test)]
    fn note(&mut self, number: u64, ranges: Vec<(usize, usize)>) {
        self.note_joined(number, Arc::new(joined(ranges)));
    }

    /// `ranges` are in order and joined.
    fn note_joined(&mut self, number: u64, ranges: DirtyRanges) {
        if ranges.is_empty() {
            return;
        }
        match self.0.iter_mut().find(|s| s.0 == number) {
            Some((_, all)) => *all = Arc::new(joined([all.as_slice(), ranges.as_slice()].concat())),
            None => self.0.push((number, ranges)),
        }
    }

    /// Sends up to `number` are of no use any more.
    fn forget(&mut self, number: u64) {
        self.0.retain(|s| s.0 > number);
    }

    /// Adds to `out` what sends after `number` took of `[from, to)`.
    fn near(&self, number: u64, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
        for (_, ranges) in self.0.iter().filter(|s| s.0 > number) {
            let first = ranges.partition_point(|r| r.1 <= from);
            out.extend(ranges[first..].iter().take_while(|r| r.0 < to).copied());
        }
    }

    #[cfg(test)]
    fn of(all: &[(usize, usize, u64)]) -> SentRuns {
        let mut sent = SentRuns::default();
        for &(a, b, number) in all {
            sent.note(number, vec![(a, b)]);
        }
        sent
    }
}

/// The copies in the card's memory whose CPU side changed since they were
/// last asked: each with the changed offsets, in order and joined where
/// they touch. The ranges are taken: the caller copies them to the card's
/// side (`Host::card_before`).
///
/// With [`relay`], `sent_as` is the number of the send that takes them
/// (`crate::host`'s order of the queue): each range is noted with it, in
/// the same lock that took it, so that a merge of pieces fetched before
/// that send knows the card did not hold these bytes yet
/// ([`Shadow::card_merge_relay`]). Notes of sends that every fetch still to
/// be merged came after are dropped.
pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, DirtyRanges)> {
    let mut out = Vec::new();
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    let shared = card_dirty_shared();
    if dirty_flags() && card_touched_list() {
        // (Taken whole, then let go: a touch while these are asked goes on
        // the next list, and its lock is never held with a copy's.)
        let touched = std::mem::take(&mut *TOUCHED.lock().unwrap_or_else(|e| e.into_inner()));
        for weak in touched {
            if let Some(shadow) = weak.upgrade() {
                card_dirty_one(shadow, sent_as, fetched, shared, &mut out);
            }
        }
        // The copies gone are taken out now and then, not at every asking.
        static ASKED: AtomicU64 = AtomicU64::new(0);
        if ASKED.fetch_add(1, Ordering::Relaxed).is_multiple_of(64) {
            CARDED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(weak, _)| weak.strong_count() > 0);
        }
        return out;
    }
    let mut carded = CARDED.lock().unwrap_or_else(|e| e.into_inner());
    // (The walk asks every copy: the list's copies are asked with them.)
    TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let flags = dirty_flags();
    carded.retain(|(weak, touched)| {
        // (The asking below would find the same mark down and take nothing.)
        if flags && !touched.load(Ordering::Acquire) {
            return weak.strong_count() > 0;
        }
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        card_dirty_one(shadow, sent_as, fetched, shared, &mut out);
        true
    });
    out
}

/// [`card_dirty`]'s asking of one copy: its changed ranges (and masks) are
/// taken if its mark is up, and put in `out` with it if there are any.
fn card_dirty_one(shadow: Arc<Shadow>, sent_as: u64, fetched: u64, shared: bool, out: &mut Vec<(Arc<Shadow>, DirtyRanges)>) {
    {
        let ranges = shadow
            .card
            .as_ref()
            .filter(|c| c.touched.swap(false, Ordering::AcqRel))
            .map(|c| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                let ranges = Arc::new(joined(std::mem::take(&mut *dirty)));
                if relay() {
                    let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                    sent.forget(fetched);
                    // (The same ranges, or a copy of them as before.)
                    sent.note_joined(sent_as, if shared { ranges.clone() } else { Arc::new(ranges.to_vec()) });
                }
                // The masks with them, numbered as they are (a copy with
                // masks alone is there with no range): the send takes their
                // words by that number (`Shadow::card_masks_of`).
                let masked = !c.masks.lock().unwrap_or_else(|e| e.into_inner()).take(sent_as, relay(), fetched).is_empty();
                (ranges, masked)
            })
            .unwrap_or_default();
        let (ranges, masked) = ranges;
        if !ranges.is_empty() || masked {
            out.push((shadow, ranges));
        }
    }
}

/// Whether the ranges [`card_dirty`] takes are shared by `Arc` with the
/// copy's notes of what went up ([`SentRuns`]) instead of copied for them
/// (with the relay, every send: thousands of ranges a copy), and two smaller
/// steps of the same pull request: the hash passes over the ranges sent up
/// do not work out the pieces again of a range that lies in the piece the
/// last one did (`host::card_rec`), and `Batch::flush_one` with no refresh
/// pending looks nothing up (`VICTORY_CARD_DIRTY_SHARED`, on by default,
/// `=0` off; with `VICTORY_AB` naming it, on and off while the title runs).
/// The same ranges, passes and refreshes either way (the tests in
/// `card_rec`). trustno1-coder/VIctory-NVIDIA#1345 (qlfu), with the rest of
/// it (in this tree as `VICTORY_DECLARE_ACROSS_LISTS`,
/// `VICTORY_BATCH_DECLARED` and `VICTORY_SEND_ONE_PASS`): "copies in the
/// card's memory" 11.7-12.6 ms to 8.7-11.4 ms, 1.6 % more frames. Here (RTX
/// 5070, Series S 1080p, two 900 s in-run A/Bs): -1.08 +- 1.22 and -1.66 +-
/// 1.19 ms of frame, preparing -1.47 +- 0.99 ms in the second.
pub(crate) fn card_dirty_shared() -> bool {
    crate::toggled!("VICTORY_CARD_DIRTY_SHARED")
}

/// Diagnostics (`crate::host::upcheck`, nothing in the air): copies whose
/// pages the write watch and the guards hold for unchanged since they were
/// taken, compared with title memory, `most` bytes a call in turn. `say` gets
/// the copy, the title address of a page that is not the same, the words that
/// differ and the first of them (its address, the copy's value, title
/// memory's). Returns the bytes compared.
pub(crate) fn stale_pages(most: usize, say: &mut dyn FnMut(&Shadow, usize, usize, (usize, u32, u32))) -> usize {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut all: Vec<Arc<Shadow>> = buffers_read().values().filter_map(|e| e.shadow.clone()).collect();
    all.extend(LOOSE.write().unwrap_or_else(|e| e.into_inner()).values().cloned());
    // (A thin copy's bytes are title memory's: nothing to compare.)
    all.retain(|s| s.place.is_none() && s.watched.load(Ordering::Relaxed) == 1 && !s.card_thin());
    all.sort_by_key(|s| s.id);
    let next = NEXT.load(Ordering::Relaxed);
    let turn = all.partition_point(|s| s.id < next);
    let mut done = 0;
    let mut title = vec![0u8; PAGE];
    for shadow in all[turn..].iter().chain(&all[..turn]) {
        if done >= most {
            NEXT.store(shadow.id, Ordering::Relaxed);
            break;
        }
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        // (What it finds written stays noted for the next refresh.)
        let Some((_, written)) = crate::watch::writes(start, end, true) else {
            continue;
        };
        let written: std::collections::HashMap<usize, u64> = written.into_iter().collect();
        let copied = shadow.copied_look().clone();
        for (i, &at) in copied.iter().enumerate() {
            let page = start / PAGE + i;
            if at == 0 || written.get(&page).is_some_and(|&w| w > at) {
                continue;
            }
            let (lo, hi) = ((page * PAGE).max(start), ((page + 1) * PAGE).min(end));
            let title = &mut title[..hi - lo];
            if !crate::host::read_into(lo as *const u8, title) {
                continue;
            }
            done += hi - lo;
            // SAFETY: inside the mapping; nothing is in the air and the
            // submission lock is held.
            let held = unsafe { std::slice::from_raw_parts(shadow.data().add(lo - start).cast_const(), hi - lo) };
            if held == title {
                continue;
            }
            let word = |b: &[u8], k: usize| u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
            let differ: Vec<usize> = (0..(hi - lo) & !3).step_by(4).filter(|&k| word(held, k) != word(title, k)).collect();
            // Written meanwhile: not stale, and the next refresh sees it.
            let again = crate::watch::writes(lo, hi, true).is_none_or(|(_, w)| w.iter().any(|&(p, w)| p == page && w > at));
            if let Some(&k) = differ.first()
                && !again
            {
                say(shadow, lo, differ.len(), (lo + k, word(held, k), word(title, k)));
            }
        }
    }
    done
}

/// Whether [`copy_all`] (and [`copy_all_streamed`]) also spreads many short
/// copies over the helper threads (`VICTORY_COPY_RUNS_WIDE=1`; off by
/// default; with `VICTORY_AB` naming it, on and off while the title runs;
/// read once a call): at least [`WIDE_RUNS`] of them and more than one piece
/// of work's bytes ([`WIDE_JOB`]), so that there are two pieces at least.
/// Without it only copies of more than 4 MiB in all were spread, whatever
/// their number: a submission's runs out of the CPU sides into its send
/// memory (`crate::host::send::take`) are thousands of a few KiB each, a few
/// MiB in all, on the submitting thread.
///
/// From trustno1-coder/VIctory-NVIDIA abf4fe07 (wrq2007, 29 Nov, GPL-3.0;
/// "Parallelize many small submission-owned copy runs": at least 64 runs,
/// and bytes for more than one task; unmeasured there; part 3's #23). There
/// the pieces of work are 128 KiB and the copies went wide from 256 KiB;
/// here they are [`WIDE_JOB`] and 4 MiB, kept as they are: the rule is the
/// same, at this tree's sizes. The same bytes are copied either way.
fn copy_runs_wide() -> bool {
    crate::asked!("VICTORY_COPY_RUNS_WIDE")
}

/// The fewest copies [`copy_runs_wide`] spreads.
const WIDE_RUNS: usize = 64;

/// Whether `copies` copies of `bytes` in all go wide ([`copy_all`]); `runs`:
/// [`copy_runs_wide`].
fn goes_wide(copies: usize, bytes: usize, runs: bool) -> bool {
    bytes > 4 << 20 || (runs && copies >= WIDE_RUNS && bytes > WIDE_JOB)
}

/// Copies of memory (from, to, bytes: apart), on several threads if they are
/// many.
pub(crate) fn copy_all(copies: Vec<(usize, usize, usize)>) {
    let bytes: usize = copies.iter().map(|c| c.2).sum();
    if goes_wide(copies.len(), bytes, copy_runs_wide()) {
        wide(copy_jobs(copies));
        return;
    }
    for (src, dst, len) in copies {
        // SAFETY: the caller's ranges.
        unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
    }
}

/// Copies of memory given to the kept threads and not waited for yet
/// ([`copy_all_beside`]). Dropped, it waits.
pub(crate) struct Beside(Mutex<Option<Spread>>);

impl Beside {
    /// Returns when the copies are done; this thread runs those of them no
    /// helper has taken meanwhile. Again: at once.
    pub(crate) fn join(&self) {
        let spread = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(spread) = spread {
            spread.finish();
        }
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        self.join();
    }
}

/// Bytes from which [`copy_all_beside`] gives its copies to the kept
/// threads: less is copied by the caller, sooner than a thread is woken.
const BESIDE_LEAST: usize = 512 << 10;

/// [`copy_all`] (`streamed`: [`copy_all_streamed`]), not waited for: the
/// copies are done when what is returned has been joined (or dropped). Until
/// then the caller keeps both sides of every copy as they are: nothing reads
/// the destinations, nothing writes the sources. Below [`BESIDE_LEAST`] bytes
/// they are copied here, as [`copy_all`] copies them.
/// (ReZOnGithub/VIctory-lap 003e55a's `copy_all_beside`, on our [`Spread`].)
pub(crate) fn copy_all_beside(copies: Vec<(usize, usize, usize)>, streamed: bool) -> Beside {
    let bytes: usize = copies.iter().map(|c| c.2).sum();
    if bytes < BESIDE_LEAST {
        if streamed {
            copy_all_streamed(copies);
        } else {
            copy_all(copies);
        }
        return Beside(Mutex::new(None));
    }
    let _wide = crate::timeline::span("work given to threads, not waited for");
    #[cfg(feature = "diagnostics")]
    counted(0, 1);
    Beside(Mutex::new(Some(Spread::start(copy_jobs_with(copies, streamed), 0))))
}

#[cfg(test)]
mod beside_tests {
    use super::copy_all_beside;

    fn filled(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    /// Below the threshold the copies are done when `copy_all_beside`
    /// returns; above it, when the `Beside` is joined or dropped; joined
    /// twice, the second returns at once.
    #[test]
    fn copies_beside_are_done_when_joined_or_dropped() {
        for (n, pieces) in [(100usize, 1usize), (300 << 10, 3), (3 << 20, 4), (5 << 20, 1)] {
            let src = filled(n, n as u8);
            let mut dst = vec![0u8; n];
            let cut = n / pieces;
            let copies: Vec<(usize, usize, usize)> = (0..pieces)
                .map(|p| {
                    let at = p * cut;
                    let len = if p + 1 == pieces { n - at } else { cut };
                    (src.as_ptr() as usize + at, dst.as_mut_ptr() as usize + at, len)
                })
                .collect();
            let beside = copy_all_beside(copies, false);
            if n < super::BESIDE_LEAST {
                assert!(src == dst, "{n} bytes: copied at once");
            }
            if !pieces.is_multiple_of(2) {
                beside.join();
                beside.join();
                assert!(src == dst, "{n} bytes in {pieces}: joined");
            }
            drop(beside);
            assert!(src == dst, "{n} bytes in {pieces}: dropped");
        }
    }
}

/// [`copy_all`] into write-combined memory (the sends' memory,
/// `crate::host::send`) by streaming stores ([`crate::safecopy::stream`]).
pub(crate) fn copy_all_streamed(copies: Vec<(usize, usize, usize)>) {
    let bytes: usize = copies.iter().map(|c| c.2).sum();
    if goes_wide(copies.len(), bytes, copy_runs_wide()) {
        wide(copy_jobs_with(copies, true));
        return;
    }
    for (src, dst, len) in copies {
        // SAFETY: the caller's ranges.
        unsafe { crate::safecopy::stream_copy(dst as *mut u8, src as *const u8, len) };
    }
    crate::safecopy::stream_fence();
}

/// What [`Shadow::nothing_new_snap`] found.
#[derive(Clone, Copy)]
enum Snap {
    /// Nothing new.
    Skip,
    /// Something to copy, or to ask.
    Update,
    /// Looked at one by one ([`Shadow::nothing_new`]).
    Alone,
    /// The journal tells, for `[from, to)`: nothing new if nothing there was
    /// written after `least`. `exact`: every page was taken then, so "no"
    /// is the look's own answer. `needs` and `moved`, for the copy's stamp
    /// ([`checks::Stamp::set`]), as they were when `least` was found.
    Check { from: usize, to: usize, least: u64, exact: bool, needs: u64, moved: u64 },
}

/// Of up to 32 refreshes (copy, from, to), those that may copy something, a
/// bit each in order, as [`Shadow::nothing_new`] of each would tell, with one
/// read of the journal for all (`VICTORY_NOTHING_NEW_BATCH`, see
/// [`checks::batched`]; `filter_nothing_new_chunk` of
/// trustno1-coder/VIctory-NVIDIA pull request 1373, qlfu); and how many copy
/// nothing. No lock of a copy is held while the journal is.
pub(crate) fn nothing_new_chunk(batch: &[(Arc<Shadow>, usize, usize)]) -> (u32, u64) {
    debug_assert!(batch.len() <= 32);
    let mut snaps = [Snap::Skip; 32];
    let (mut changed, mut alone, mut same) = (0u32, 0u32, 0u64);
    let mut check = false;
    for (i, (shadow, from, to)) in batch.iter().enumerate() {
        snaps[i] = shadow.nothing_new_snap(*from, *to - *from);
        match snaps[i] {
            Snap::Skip => same += 1,
            Snap::Update => changed |= 1 << i,
            Snap::Alone => alone |= 1 << i,
            Snap::Check { .. } => check = true,
        }
    }
    if check {
        // (Before the journal is read: what is counted later is not in it.)
        let notes = checks::stamps_armed().then(checks::notes);
        let journal = crate::watch::journal_read();
        checks::count(checks::Count::Batches);
        for (i, snap) in snaps.iter().enumerate().take(batch.len()) {
            let &Snap::Check { from, to, least, exact, needs, moved } = snap else {
                continue;
            };
            if journal.nothing_new_least(from, to, least) {
                same += 1;
                checks::count(checks::Count::BatchedLooks);
                if let Some(notes) = notes {
                    let start = batch[i].0.start as usize;
                    batch[i].0.stamp.set(start, from - start, to - start, notes, needs, moved);
                }
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from) as u64);
                }
            } else if exact {
                changed |= 1 << i;
            } else {
                alone |= 1 << i;
            }
        }
    }
    checks::count_n(checks::Count::BatchedAlone, u64::from(alone.count_ones()));
    while alone != 0 {
        let i = alone.trailing_zeros() as usize;
        alone &= alone - 1;
        let (shadow, from, to) = &batch[i];
        if shadow.nothing_new(*from, *to - *from) {
            same += 1;
        } else {
            changed |= 1 << i;
        }
    }
    (changed, same)
}

/// Whether [`send_copied`] finds the copies in the card's memory that a title
/// buffer copy writes by where they start (`VICTORY_SEND_COPIED_FIND=1`; off
/// by default; also by `VICTORY_AB`, once named there or set), not by making
/// every one of them alive and testing its span. Port of
/// Kemerd/VIctory-NVIDIA-RT `VICTORY_SEND_COPIED_FIND` ("4,029 copies in the
/// frame of the complaint, of which one or two hold a given destination";
/// its bench: 34 us a call, about 0.5 ms a frame at 15 copies and 3 ms at
/// 100). The copies are kept by start from when the switch is read first,
/// as the first copy in the card's memory is made ([`card_joins`]); if any
/// was made before (`CARDED_SINCE`), they are all found the old way. The same
/// copies are found either way.
fn send_copied_find() -> bool {
    if !send_find_armed() {
        return false;
    }
    crate::asked!("VICTORY_SEND_COPIED_FIND")
}

/// Whether the copies in the card's memory are kept by start too (read once:
/// `VICTORY_SEND_COPIED_FIND` set, or named by `VICTORY_AB`).
fn send_find_armed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        let named = crate::ab::bit("VICTORY_SEND_COPIED_FIND").is_some();
        #[cfg(not(feature = "diagnostics"))]
        let named = false;
        // (Copies made from here on are kept by start; any made earlier is
        // only in `CARDED`.)
        let on = named || std::env::var_os("VICTORY_SEND_COPIED_FIND").is_some_and(|v| v != "0");
        if on {
            CARDED_SINCE.store(CARDED.lock().unwrap_or_else(|e| e.into_inner()).len(), Ordering::Relaxed);
        }
        on
    })
}

/// The copies in the card's memory by (start, [`Shadow::id`]), each with its
/// end ([`send_copied_find`]; two live copies may start at one address), and
/// the longest ever held: a copy that holds an address starts at most so far
/// below it. Dead copies are dropped when the table has doubled.
#[allow(clippy::type_complexity)]
static CARDED_BY_START: Mutex<(BTreeMap<(usize, u64), (usize, std::sync::Weak<Shadow>)>, usize, usize)> = Mutex::new((BTreeMap::new(), 0, 0));

/// How many copies were in [`CARDED`] when [`send_find_armed`] was first read
/// (`usize::MAX` before): copies made before then are not in
/// [`CARDED_BY_START`].
static CARDED_SINCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// Of copies by (start, id) with their ends, those that hold some of `[dst,
/// end)`, `longest` the longest of them (Kemerd/VIctory-NVIDIA-RT
/// `overlapping`).
fn holding<V>(by_start: &BTreeMap<(usize, u64), (usize, V)>, longest: usize, dst: usize, end: usize) -> impl Iterator<Item = &V> {
    by_start
        .range((dst.saturating_sub(longest), 0)..(end, 0))
        .filter(move |&(&(start, _), &(stop, _))| start < end && stop > dst)
        .map(|(_, (_, v))| v)
}

/// A title buffer copy was done on the CPU into `[dst, dst + len)`: all of it
/// goes up to the copies in the card's memory that hold it, whether their
/// CPU side held the same before or not. Left out is what shaders in the air
/// may be writing (such a copy waits for them, or is done on the card).
pub(crate) fn send_copied(dst: usize, len: usize) {
    let copies = if send_copied_find() && CARDED_SINCE.load(Ordering::Relaxed) == 0 {
        let end = dst.saturating_add(len);
        let by = CARDED_BY_START.lock().unwrap_or_else(|e| e.into_inner());
        let found: Vec<Arc<Shadow>> = holding(&by.0, by.1, dst, end).filter_map(std::sync::Weak::upgrade).collect();
        drop(by);
        checks::count(checks::Count::SendFound);
        checks::count_n(checks::Count::SendCopies, found.len() as u64);
        found
    } else {
        carded_copies()
    };
    for shadow in copies {
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        let (from, to) = (dst.max(start), (dst + len).min(end));
        if from >= to {
            continue;
        }
        let busy: Vec<(usize, usize)> =
            shadow.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().filter(|&(a, b)| a < to && b > from).collect();
        for (a, b) in outside(from, to, busy) {
            shadow.copy(a, b);
        }
    }
}

/// The copies in the card's memory (diagnostics: `crate::host::upcheck`).
pub(crate) fn carded_copies() -> Vec<Arc<Shadow>> {
    CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|(w, _)| w.upgrade()).collect()
}

/// Ranges in order, those that overlap or touch as one.
fn joined(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if joined_in_place() {
        return joined_here(ranges);
    }
    // (The sort that finds what is in order already: they come as a few
    // stretches of tens of thousands in order, put behind one another.)
    ranges.sort();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// Whether [`joined`] joins in the vector it is given, and sorts only what is
/// not in order (`VICTORY_BATCH_DECLARED=1`, with the rest of
/// trustno1-coder/VIctory-NVIDIA pull request 1345, qlfu: "copies in the
/// card's memory" 11.7-12.6 -> 8.7-11.4 ms a frame, Ryzen 7 5700X, RTX 4070
/// Ti; off by default; also by `VICTORY_AB`). The same ranges come out.
fn joined_in_place() -> bool {
    crate::asked!("VICTORY_BATCH_DECLARED")
}

/// [`joined`] in place.
fn joined_here(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.len() < 2 {
        return ranges;
    }
    if !ranges.is_sorted() {
        ranges.sort();
    }
    let mut out = 0;
    for i in 1..ranges.len() {
        let (from, to) = ranges[i];
        if from <= ranges[out].1 {
            ranges[out].1 = ranges[out].1.max(to);
        } else {
            out += 1;
            ranges[out] = (from, to);
        }
    }
    ranges.truncate(out + 1);
    ranges
}

/// Runs of pieces to hash again (`Host::card_before`), those that overlap
/// or touch as one, in order: every piece of `runs` is in the result once
/// and no other piece is. Ranges sent up lie close together (514 a frame
/// for 87 MB in run 102), and each had a pass of its own over its pieces,
/// so a piece that held several ranges was hashed once for each.
pub(crate) fn joined_piece_runs(mut runs: Vec<CardSpan>) -> Vec<CardSpan> {
    runs.sort_unstable_by_key(|r| r.first);
    let mut out: Vec<CardSpan> = Vec::new();
    for run in runs {
        match out.last_mut() {
            Some(last) if run.first <= last.first + last.pieces => {
                last.pieces = last.pieces.max(run.first + run.pieces - last.first);
                last.to = last.to.max(run.to);
            }
            _ => out.push(run),
        }
    }
    out
}

/// A declared range of a copy in the card's memory, as the compare on the
/// card takes it: its offsets in the copy, its first 64 KiB piece (pieces
/// are cut at multiples of 64 KiB of title memory; piece 0 holds offset
/// 0), how many pieces hold it, and where the copy starts in piece 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

/// [`CardSpan`] for offsets `[from, to)` (`from < to`) of a copy of title
/// memory from `start` on.
fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
    }
}

/// The offsets of piece `i` of `span` that lie in the span, for a copy of
/// `len` bytes of title memory from `start` on: what is fetched and merged
/// of a piece the compare found differing.
fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

/// The offsets [`Shadow::card_hashed`] gives, for a card's buffer of `size`
/// bytes for title memory from `start` on.
fn card_hashed_of(start: usize, size: usize, piece: usize) -> (usize, usize) {
    let (lo, hi) = piece_at(start, size, piece);
    (lo & !15, hi.next_multiple_of(16))
}

/// The hash passes' runs over offsets `each` of a copy of `len` bytes of
/// title memory from `start` on, as [`Shadow::card_run`] makes them, the
/// next of the same pieces folded in (`host::card_rec`'s folding with
/// `joins`, before the same pieces are joined): with
/// [`card_dirty_shared`], a range that lies in the one piece of the run
/// before it only widens that run, and its pieces are not worked out again
/// (tens of thousands of ranges a frame, mostly a few words each, beside
/// one another). trustno1-coder/VIctory-NVIDIA#1345 (qlfu).
fn card_runs_folded_of(start: usize, len: usize, each: impl Iterator<Item = (usize, usize)>) -> Vec<CardSpan> {
    let mut runs: Vec<CardSpan> = Vec::new();
    // The offsets of the last run's piece, if it has one alone.
    let mut piece: Option<(usize, usize)> = None;
    for (a, b) in each {
        let to = b.min(len);
        if let (Some((lo, hi)), Some(last)) = (piece, runs.last_mut()) {
            // (`card_run`'s cut, and its one piece is the last run's.)
            let from = a.min(to.saturating_sub(1));
            if from < to && lo <= from && to <= hi {
                last.to = last.to.max(to as u32);
                continue;
            }
        }
        let run = card_span_of(start, a.min(to.saturating_sub(1)), to);
        match runs.last_mut() {
            Some(last) if (last.first, last.pieces) == (run.first, run.pieces) => last.to = last.to.max(run.to),
            _ => {
                piece = (run.pieces == 1).then(|| piece_at(start, len, run.first as usize));
                runs.push(run);
            }
        }
    }
    runs
}

#[cfg(test)]
mod card_tests {
    use super::{CardSpan, PIECE, card_hashed_of, card_piece_of, card_runs_folded_of, card_span_of, joined, joined_here, joined_piece_runs};

    /// The runs folded without working out again the pieces of a range in
    /// the last run's one piece are those of working out every range's
    /// (`card_run`) and folding the next of the same pieces in, as
    /// `host::card_rec` does: ranges in order, few words beside one another,
    /// over piece ends, past the copy's end, out of order (the masked
    /// pages' ranges come after the others), at starts inside a piece.
    #[test]
    fn folded_runs_are_those_of_every_range() {
        let folded = |start: usize, len: usize, ranges: &[(usize, usize)]| {
            let mut runs: Vec<CardSpan> = Vec::new();
            for &(a, b) in ranges {
                let to = b.min(len);
                let run = card_span_of(start, a.min(to.saturating_sub(1)), to);
                match runs.last_mut() {
                    Some(last) if (last.first, last.pieces) == (run.first, run.pieces) => last.to = last.to.max(run.to),
                    _ => runs.push(run),
                }
            }
            runs
        };
        let mut seed = 31u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize
        };
        for round in 0..500 {
            let start = 0x1000_0000 + 16 * (random() % (2 * PIECE / 16));
            let len = 1 + random() % (6 * PIECE);
            let mut ranges = Vec::new();
            let mut at = random() % 64;
            while at < len + PIECE && ranges.len() < 400 {
                let n = match random() % 6 {
                    0 => PIECE / 2 + random() % (2 * PIECE),
                    1 => 1 + random() % 300,
                    _ => 4 * (1 + random() % 16),
                };
                ranges.push((at, at + n));
                at += n + random() % (PIECE / 4);
            }
            // Some out of order after them, as the masked pages' are.
            for _ in 0..random() % 4 {
                let a = random() % (len + 64);
                ranges.push((a, a + 1 + random() % (PIECE + 64)));
            }
            assert_eq!(card_runs_folded_of(start, len, ranges.iter().copied()), folded(start, len, &ranges), "round {round}");
        }
        // Each range in the last one's piece, and one back in the piece
        // before after them.
        let ranges = [(8, 16), (20, 40), (PIECE - 4, PIECE), (PIECE + 8, PIECE + 12), (PIECE - 8, PIECE - 4)];
        assert_eq!(card_runs_folded_of(0x2000_0000, 4 * PIECE, ranges.iter().copied()), folded(0x2000_0000, 4 * PIECE, &ranges));
    }

    /// Joined runs hold every piece of the runs given, once, and no other.
    #[test]
    fn piece_runs_join_without_losing_or_adding_pieces() {
        let run = |first: u32, pieces: u32| CardSpan {
            from: first * 65536,
            to: (first + pieces) * 65536,
            first,
            pieces,
            skew: 7,
        };
        let runs = vec![run(40, 1), run(3, 2), run(4, 1), run(5, 3), run(40, 1), run(9, 1), run(41, 2), run(100, 1)];
        let mut wanted: Vec<u32> = runs.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let joined = joined_piece_runs(runs);
        let got: Vec<u32> = joined.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        assert_eq!(got, wanted);
        assert_eq!(joined.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(), [(3, 5), (9, 1), (40, 3), (100, 1)]);
        assert!(joined.iter().all(|r| r.skew == 7));
        assert!(joined_piece_runs(Vec::new()).is_empty());
    }

    /// The offsets the compare's shader takes for a piece (`CARD_COMPARE`
    /// in host.rs), before it widens them to 16 bytes.
    fn shader_piece(span: &CardSpan, i: u32) -> (u32, u32) {
        let piece = span.first + i;
        let lo = piece * 65536;
        let lo = if lo > span.skew { lo - span.skew } else { 0 };
        let hi = (piece + 1) * 65536 - span.skew;
        (lo.max(span.from), hi.min(span.to))
    }

    /// The pieces of a span cover it without gaps, and the shader's
    /// arithmetic names the same bytes as ours.
    #[test]
    fn the_shader_and_the_merge_cut_the_same_pieces() {
        for start in [0usize, 4096, PIECE - 16, PIECE, 3 * PIECE + 0x1f00, 0xd_b790_df00] {
            let len = 5 * PIECE + 4096;
            for (from, to) in [(0, len), (0, 1), (16, PIECE), (PIECE - 4, PIECE + 4), (2 * PIECE, len), (12345, 4 * PIECE + 7)] {
                let span = card_span_of(start, from, to);
                let mut at = from;
                for i in 0..span.pieces {
                    let (lo, hi) = card_piece_of(start, len, &span, i);
                    assert_eq!(lo, at, "{start:#x} {from} {to} piece {i}");
                    assert!(hi > lo && hi - lo <= PIECE);
                    assert_eq!(shader_piece(&span, i), (lo as u32, hi as u32), "{start:#x} {from} {to} piece {i}");
                    at = hi;
                }
                assert_eq!(at, to, "{start:#x} {from} {to}");
            }
        }
    }

    /// Changed ranges are joined where they overlap or touch, and only there.
    /// What is fetched of a piece to hash it is what the shader hashes.
    #[test]
    fn a_piece_is_hashed_here_as_on_the_card() {
        for start in [0usize, 0x10_0000, 0xd_5edb_c780, 0x12_3456_7008] {
            for size in [1usize << 16, 5 << 16, 0x20_0000] {
                let span = card_span_of(start, 0, size);
                for i in 0..span.pieces {
                    // As `CARD_COMPARE` has it.
                    let (piece, skew, size) = (span.first + i, span.skew, size as u32);
                    let lo = (piece * 65536).saturating_sub(skew);
                    let hi = ((piece + 1) * 65536 - skew).min(size);
                    let shader = (lo & !15, (hi + 15) & !15);
                    let here = card_hashed_of(start, size as usize, piece as usize);
                    assert_eq!((here.0 as u32, here.1 as u32), shader, "start {start:#x} size {size:#x} piece {piece}");
                }
            }
        }
    }

    #[test]
    fn ranges_join_where_they_touch() {
        assert_eq!(joined(vec![(8, 12), (0, 4), (4, 6), (10, 20), (30, 31)]), [(0, 6), (8, 20), (30, 31)]);
        assert!(joined(Vec::new()).is_empty());
    }

    /// The join in place (`VICTORY_BATCH_DECLARED`) gives what the join
    /// always did, sorted input or not.
    #[test]
    fn ranges_joined_in_place_are_the_same() {
        let mut seed = 0x1234_5678u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for round in 0..5_000 {
            let mut ranges: Vec<(usize, usize)> = (0..next() % 40).map(|_| (next() % 300, next() % 30)).map(|(a, n)| (a, a + n)).collect();
            if round % 3 == 0 {
                ranges.sort();
            }
            assert_eq!(joined_here(ranges.clone()), joined(ranges.clone()), "{ranges:?}");
        }
        assert_eq!(joined_here(vec![(0, 4), (4, 8), (12, 16), (14, 20)]), [(0, 8), (12, 20)]);
    }
}

/// Whether the copy-back of what shaders wrote runs on a thread of its own,
/// beside the submitting thread and outside the submission lock
/// (`VICTORY_RELAY=1` or `2`; off by default; not with kept snapshots,
/// [`keeps`]). `crate::host::relay` says what it does; here it changes
/// what a copy keeps:
///
/// - the ranges shaders may be writing are counted per submission
///   ([`Flights`]): a range two flights declared stays closed to refreshes
///   until both have been copied back;
/// - the merge of what the card wrote never stores into memory the card
///   may be writing ([`merge_piece`]): what it learns goes into title
///   memory and into the copy's reference (the snapshot, or the CPU's side
///   of a copy in the card's memory), under that reference's lock;
/// - what goes up to a copy in the card's memory is numbered
///   ([`card_dirty`]), so that a merge can tell the title's bytes the card
///   had not received from bytes the card wrote.
pub(crate) fn relay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default (stage 2, `crate::host::relay_exact`); `VICTORY_RELAY=0`
    // turns it off, `=1` asks for the first stage.
    // The crate's own tests run without it unless they ask: several of
    // them look at title memory right after a submission, which the
    // relay's landing thread may still be writing.
    *ON.get_or_init(|| std::env::var("VICTORY_RELAY").map_or(!cfg!(test), |v| v == "1" || v == "2") && !keeps())
}

/// The submission being prepared (its number among those started): what
/// [`Shadow::writing`] counts a declared range for ([`Flights`]).
static PREPARED: AtomicU64 = AtomicU64::new(0);

/// A submission's preparing begins (`crate::host`, under the submission
/// lock).
pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

/// With [`relay`]: the number of the last send of changed ranges to the
/// card (`crate::host`'s order of the queue) that every fetch still to be
/// merged came after. Notes of sends up to it are of no use any more.
static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

/// A fetch sent after send `number` is the oldest one that may still be
/// merged ([`RELAY_FETCHED`]).
pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

/// With [`relay`]: how many submissions that are not copied back yet
/// declared each range shaders may be writing (range, count, the last
/// submission that declared it).
///
/// Without it a range declared by two flights was one entry, and the end
/// of the first flight's copy-back removed it while the second was still
/// writing: the next refresh would have put title bytes over what the
/// second flight's shaders were writing.
#[derive(Default)]
struct Flights(std::collections::HashMap<(usize, usize), (u32, u64)>);

impl Flights {
    /// Submission `number` declares `range`: counted once for it, however
    /// often it declares it.
    fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, number));
        if f.0 == 0 || f.1 != number {
            *f = (f.0 + 1, number);
        }
    }

    /// One submission that declared `ranges` (each once) is copied back:
    /// the ranges no other submission still holds, in order.
    fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) if f.0 > 1 => f.0 -= 1,
                Some(_) => {
                    self.0.remove(range);
                    free.push(*range);
                }
                // Not counted (declared before anything counted): free.
                None => free.push(*range),
            }
        }
        free.sort_unstable();
        free
    }
}

/// The relay's merge of a stretch of a copy ([`relay`]). `now` is what the
/// card's memory holds, read once; `held` is the copy's reference for the
/// stretch (its snapshot, or the CPU's side of a copy in the card's
/// memory): what the card's memory held when it was last looked at;
/// `title` is title memory as just read. Every byte the card changed
/// (`now` differs from `held`) goes into `title` and into `held`; every
/// other byte of both stays as it is, so a byte the title wrote and the
/// card did not keeps the title's value. Whether `title` changed.
///
/// Nothing is stored into `now`'s source: the card may be writing it for a
/// later flight at this moment, and a store there, even of the value just
/// read, could undo that write. (The merge of a waited-for submission
/// stores every byte of a differing stretch back into the copy.)
fn merge_piece(now: &[u8], held: &mut [u8], title: &mut [u8]) -> bool {
    let mut differs = 0u8;
    for ((n, h), t) in now.iter().zip(held.iter_mut()).zip(title.iter_mut()) {
        let wrote = if *n != *h { 0xffu8 } else { 0 };
        let merged = (*t & !wrote) | (*n & wrote);
        differs |= merged ^ *t;
        *t = merged;
        *h = (*h & !wrote) | (*n & wrote);
    }
    differs != 0
}

/// `[from, to)` without the ranges of `skip`, in order.
fn outside(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

#[cfg(test)]
mod relay_tests {
    use super::{Flights, changed_runs, merge_piece, outside};

    /// A range two flights declared is free only when both are done, in
    /// either order; a submission that declares it many times counts once.
    #[test]
    fn a_range_stays_closed_until_every_flight_that_declared_it_is_done() {
        let (a, b) = ((0x1000, 0x2000), (0x1800, 0x3000));
        let mut flights = Flights::default();
        for _ in 0..3 {
            flights.declare(a, 7);
        }
        flights.declare(b, 7);
        flights.declare(a, 8);
        // Flight 7 lands: `a` is still flight 8's, `b` was only flight 7's.
        assert_eq!(flights.done(&[a, b]), vec![b]);
        // Declared again meanwhile by a third.
        flights.declare(a, 9);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        assert!(flights.0.is_empty());
        // The later flight first: the same.
        flights.declare(a, 1);
        flights.declare(a, 2);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        // A range never counted is free at once.
        assert_eq!(flights.done(&[b]), vec![b]);
    }

    /// The merge moves exactly the bytes the card changed, into title
    /// memory and into the reference, and stores nothing else.
    #[test]
    fn the_merge_stores_only_what_the_card_changed() {
        let held0: Vec<u8> = (0..200u32).map(|i| (i * 5 + 1) as u8).collect();
        let mut now = held0.clone();
        for at in [0usize, 3, 4, 5, 64, 199] {
            now[at] ^= 0x33;
        }
        // The title wrote other bytes meanwhile, and one the card wrote too.
        let mut title = held0.clone();
        for at in [1usize, 5, 100] {
            title[at] = 0xee;
        }
        let title0 = title.clone();
        let mut held = held0.clone();
        assert!(merge_piece(&now, &mut held, &mut title));
        for at in 0..200 {
            if now[at] != held0[at] {
                assert_eq!((title[at], held[at]), (now[at], now[at]), "the card's byte at {at}");
            } else {
                assert_eq!((title[at], held[at]), (title0[at], held0[at]), "untouched at {at}");
            }
        }
        // Again with nothing new: nothing changes and nothing is reported.
        let (title1, held1) = (title.clone(), held.clone());
        assert!(!merge_piece(&now, &mut held, &mut title));
        assert_eq!((title, held), (title1, held1));
    }

    #[test]
    fn ranges_are_cut_out() {
        assert_eq!(outside(10, 50, vec![]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(0, 10), (50, 60)]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(30, 35), (0, 12), (34, 40), (48, 99)]), vec![(12, 30), (40, 48)]);
        assert_eq!(outside(10, 50, vec![(0, 99)]), vec![]);
    }

    /// A model of a copy in the PC's memory under the relay: the card
    /// writes `copy` directly; `snap` is the snapshot; `title` is title
    /// memory. Flight A and flight B declare overlapping ranges and both
    /// are in the air; the title's CPU writes in between and its bytes are
    /// put in beside the flights' (`merge_under_writes`: into the copy and
    /// the snapshot); A lands while B is still writing; then B lands.
    #[test]
    fn two_flights_overlapping_ranges_and_a_cpu_write_in_between() {
        const N: usize = 64;
        let base: Vec<u8> = (0..N as u32).map(|i| i as u8).collect();
        let (mut copy, mut title) = (base.clone(), base.clone());
        // A declares [0, 40), B declares [24, 64): each byte's snapshot is
        // taken when the first range that holds it is declared.
        let (a, b) = ((0usize, 40usize), (24usize, 64usize));
        let mut snap = base.clone();
        // The card runs A: writes 4..12 and 30..34.
        for at in (4..12).chain(30..34) {
            copy[at] = 0xa0;
        }
        // The title's CPU writes 8..10 (over A's bytes), 20 and 50, after
        // A's refresh: the next submission's preparing finds them against
        // the snapshot and puts them in, into the copy and the snapshot.
        for at in [8usize, 9, 20, 50] {
            title[at] = 0x77;
        }
        for (at, n) in changed_runs(&title, &snap) {
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        // The card starts B: it has written 32..36 so far, over A's 32..34.
        for at in 32..36 {
            copy[at] = 0xb0;
        }
        // A lands (B still on the card): its range is merged. The copy is
        // read once and not written.
        let seen = copy.clone();
        {
            let mut t = title[a.0..a.1].to_vec();
            assert!(merge_piece(&seen[a.0..a.1], &mut snap[a.0..a.1], &mut t));
            title[a.0..a.1].copy_from_slice(&t);
        }
        assert_eq!(copy, seen, "the merge stores nothing into the copy");
        // A's bytes are in title memory, except where the title wrote
        // after A's shaders did (8, 9: the title's); B's first bytes came
        // along; nothing of B's range beyond A's was touched.
        for at in (4..8).chain(10..12).chain(30..32) {
            assert_eq!(title[at], 0xa0, "A's byte at {at}");
        }
        assert_eq!((title[8], title[9], title[20], title[50]), (0x77, 0x77, 0x77, 0x77));
        for at in 32..36 {
            assert_eq!(title[at], 0xb0, "B's byte so far at {at}");
        }
        // The card finishes B: 36..44.
        for at in 36..44 {
            copy[at] = 0xb1;
        }
        // The title's CPU writes 40 after B's shader did: found against
        // the snapshot at the next preparing, which is before B lands.
        title[40] = 0x55;
        for (at, n) in changed_runs(&title[b.0..b.1], &snap[b.0..b.1]) {
            let at = at + b.0;
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        // B lands.
        let seen = copy.clone();
        {
            let mut t = title[b.0..b.1].to_vec();
            assert!(merge_piece(&seen[b.0..b.1], &mut snap[b.0..b.1], &mut t));
            title[b.0..b.1].copy_from_slice(&t);
        }
        // B's results are there, never replaced by A's older ones.
        for at in 32..36 {
            assert_eq!(title[at], 0xb0);
        }
        for at in (36..40).chain(41..44) {
            assert_eq!(title[at], 0xb1, "B's byte at {at}");
        }
        assert_eq!(title[40], 0x55, "the title wrote it last");
        // In the declared ranges the copy, the snapshot and title memory
        // now agree byte for byte: nothing is left to hand back, and
        // nothing was lost.
        assert_eq!(copy[a.0..b.1], title[a.0..b.1]);
        assert_eq!(snap[a.0..b.1], title[a.0..b.1]);
        // A third merge finds nothing.
        let mut t = title.clone();
        assert!(!merge_piece(&copy, &mut snap, &mut t));
    }

    /// A model of a copy in the card's memory under the relay: `card` is
    /// the card's side, `cpu` the CPU's side, `title` title memory. The
    /// title's changed bytes go into the CPU's side at once and up to the
    /// card with a later send; pieces fetched before that send must not
    /// take the card's older bytes there for something the card wrote.
    #[test]
    fn title_bytes_not_yet_on_the_card_are_not_taken_for_shader_writes() {
        const N: usize = 48;
        let base: Vec<u8> = (0..N as u32).map(|i| (i + 100) as u8).collect();
        let (mut card, mut cpu, mut title) = (base.clone(), base.clone(), base.clone());
        // Flight A's shaders write 10..14 on the card.
        for at in 10..14 {
            card[at] = 0xa0;
        }
        // The title's CPU writes 12 (over A's) and 30; the preparing of
        // the next submission puts both into the CPU's side and notes them
        // to go up (send 5). They are not on the card yet.
        title[12] = 0x77;
        title[30] = 0x78;
        let mut noted = Vec::new();
        for (at, n) in changed_runs(&title, &cpu) {
            cpu[at..at + n].copy_from_slice(&title[at..at + n]);
            noted.push((at, at + n, 5u64));
        }
        // A's pieces are fetched after send 4, before send 5: the fetch
        // holds A's bytes and the card's old bytes at 12 and 30.
        let fetched = card.clone();
        let fetched_after = 4u64;
        // Send 5 goes up behind it.
        for &(a, b, _) in &noted {
            card[a..b].copy_from_slice(&cpu[a..b]);
        }
        // The merge leaves out what went up after the fetch.
        let skip: Vec<(usize, usize)> = noted.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)).collect();
        let mut changed = false;
        for (a, b) in outside(0, N, skip) {
            let mut t = title[a..b].to_vec();
            changed |= merge_piece(&fetched[a..b], &mut cpu[a..b], &mut t);
            title[a..b].copy_from_slice(&t);
        }
        assert!(changed);
        // A's bytes arrived; the title's two writes stand, in title memory
        // and on both sides of the copy.
        for at in [10usize, 11, 13] {
            assert_eq!((title[at], cpu[at]), (0xa0, 0xa0));
        }
        assert_eq!((title[12], cpu[12], card[12]), (0x77, 0x77, 0x77));
        assert_eq!((title[30], cpu[30], card[30]), (0x78, 0x78, 0x78));
        assert_eq!(card, cpu);
        assert_eq!(card, title);
        // Without the leaving out, the card's old byte at 30 would have
        // been taken for a shader write and put over the title's.
        let mut wrong_title = title.clone();
        let mut wrong_cpu = cpu.clone();
        merge_piece(&fetched, &mut wrong_cpu, &mut wrong_title);
        assert_eq!(wrong_title[30], base[30]);
    }
}

/// Snapshot memory kept for reuse (already touched, so no page faults).
static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// When a snapshot buffer was last taken from or given back to [`POOL`]
/// ([`crate::host::moment`]), for [`let_go_idle_snapshots`].
static POOL_USED: AtomicU64 = AtomicU64::new(0);

/// An empty buffer with room for `n` bytes, from the pool if it has one
/// of about that size: a small copy's snapshot took the 174 MB buffer kept
/// for the big heap's, which then got another, until eight of them were
/// reserved (1.4 GB in run 24).
fn pooled(n: usize) -> Vec<u8> {
    POOL_USED.store(crate::host::moment(), Ordering::Relaxed);
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let most = n.saturating_mul(4).max(1 << 20);
    let fit = pool
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= n && v.capacity() <= most)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let mut v = match fit {
        Some(i) => pool.swap_remove(i),
        None => Vec::with_capacity(n),
    };
    v.clear();
    v
}

/// How many snapshot buffers are kept (`VICTORY_SNAPSHOT_POOL`; `8`: as
/// before).
///
/// A frame gives some 330 ranges of copies in the PC's memory to shaders, and
/// most are of copies of their own; with two or three frames in the air eight
/// buffers were the eight largest, and every other snapshot was memory fresh
/// from the kernel and given back to it: 11 % of the submitting thread in the
/// opening (profile cpu-1: `NtAllocateVirtualMemory` under
/// [`Shadow::writing`]), and the page faults of filling it.
fn snapshots_kept() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("VICTORY_SNAPSHOT_POOL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024))
}

/// Returns a snapshot buffer to the pool: at most [`snapshots_kept`] kept,
/// the largest, and of those the largest one and the next ones up to `KEPT`
/// bytes in all.
fn give_back(v: Vec<u8>) {
    const KEPT: usize = 512 << 20;
    POOL_USED.store(crate::host::moment(), Ordering::Relaxed);
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    pool.push(v);
    pool.sort_by_key(|v| std::cmp::Reverse(v.capacity()));
    let (mut kept, mut total) = (0, 0usize);
    for v in pool.iter().take(snapshots_kept()) {
        total = total.saturating_add(v.capacity());
        if kept > 0 && total > KEPT {
            break;
        }
        kept += 1;
    }
    // (Given back to the kernel without the lock: milliseconds.)
    let gone = pool.split_off(kept);
    drop(pool);
    drop(gone);
}

/// What [`POOL`] keeps while the host is short of memory (less than
/// [`POOL_PRESSURED_BELOW`] of physical memory free): the smallest buffers,
/// up to this many bytes in all. They are the ones asked for most (most of a
/// frame's 330 ranges are small), and the large ones are what fills the
/// 512 MiB.
const POOL_PRESSURED_KEPT: usize = 32 << 20;

/// Free physical memory under which the host counts as short of it for
/// [`POOL`]: where [`crate::host::ram_idle_ms`] waits least too.
const POOL_PRESSURED_BELOW: u64 = 2 << 30;

/// Lets go of the snapshot buffers [`POOL`] keeps when nobody wants them.
/// Only [`give_back`] ever trimmed the pool, and only when another buffer
/// came back, so once snapshots stopped the last 512 MiB stayed for the
/// rest of the run, low memory or not (a load test: 524,123 KiB kept after
/// five idle seconds; 13 MiB private once emptied by hand). Now
/// - idle for the time the other host caches wait ([`crate::host::ram_idle_ms`])
///   and four frames, all of it goes;
/// - while the host is short of memory, all but [`POOL_PRESSURED_KEPT`]
///   goes, the largest first, whatever the size of the largest.
///
/// The next snapshot is then memory fresh from the kernel, as it was for
/// every snapshot past the pool before. Called by the once-a-second sweep.
fn let_go_idle_snapshots() {
    const IDLE_FRAMES: u64 = 4;
    let free = crate::host::available_physical_ram();
    let idle_ms = crate::host::ram_idle_ms(free);
    let idle = crate::host::long_ago(POOL_USED.load(Ordering::Relaxed), idle_ms, IDLE_FRAMES);
    let pressured = free.is_some_and(|free| free < POOL_PRESSURED_BELOW);
    let Some(most) = snapshots_to_keep(idle, pressured) else {
        return;
    };
    let gone = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        trim_pool(&mut pool, most)
    };
    // (Given back to the kernel without the lock.)
    drop(gone);
}

/// Lets go of every snapshot buffer [`POOL`] keeps, for a commit the system
/// refused ([`crate::free_spare_memory`]); the bytes let go.
pub(crate) fn let_go_snapshot_pool() -> u64 {
    let gone = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        trim_pool(&mut pool, 0)
    };
    gone.iter().map(|v| v.capacity() as u64).sum()
}

/// How many bytes of snapshot buffers [`POOL`] may keep: none once idle,
/// [`POOL_PRESSURED_KEPT`] while the host is short of memory, otherwise
/// what [`give_back`] keeps (`None`: nothing to do).
fn snapshots_to_keep(idle: bool, pressured: bool) -> Option<usize> {
    if idle {
        Some(0)
    } else if pressured {
        Some(POOL_PRESSURED_KEPT)
    } else {
        None
    }
}

/// Keeps the smallest buffers of `pool`, up to `most` bytes of capacity in
/// all, and returns the others (largest first) for the caller to free.
fn trim_pool(pool: &mut Vec<Vec<u8>>, most: usize) -> Vec<Vec<u8>> {
    pool.sort_by_key(|v| std::cmp::Reverse(v.capacity()));
    let mut total = 0usize;
    let mut keep = 0;
    for v in pool.iter().rev() {
        total = total.saturating_add(v.capacity());
        if total > most {
            break;
        }
        keep += 1;
    }
    let first_kept = pool.len() - keep;
    let kept = pool.split_off(first_kept);
    std::mem::replace(pool, kept)
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    fn sizes(pool: &[Vec<u8>]) -> Vec<usize> {
        pool.iter().map(Vec::capacity).collect()
    }

    #[test]
    fn trimming_keeps_the_smallest_up_to_the_limit() {
        let mut pool: Vec<Vec<u8>> = [8usize, 1, 4, 2].iter().map(|&n| Vec::with_capacity(n << 20)).collect();
        let gone = trim_pool(&mut pool, 7 << 20);
        assert_eq!(sizes(&pool), [4 << 20, 2 << 20, 1 << 20]);
        assert_eq!(sizes(&gone), [8 << 20]);
    }

    #[test]
    fn trimming_to_nothing_empties_the_pool() {
        let mut pool: Vec<Vec<u8>> = [3usize, 1].iter().map(|&n| Vec::with_capacity(n << 20)).collect();
        let gone = trim_pool(&mut pool, 0);
        assert!(pool.is_empty());
        assert_eq!(sizes(&gone), [3 << 20, 1 << 20]);
    }

    #[test]
    fn a_buffer_past_the_limit_goes_even_alone() {
        // `give_back` always keeps its largest buffer; under pressure that
        // one goes too.
        let mut pool = vec![Vec::<u8>::with_capacity(600 << 20)];
        let gone = trim_pool(&mut pool, POOL_PRESSURED_KEPT);
        assert!(pool.is_empty());
        assert_eq!(gone.len(), 1);
    }

    #[test]
    fn an_idle_pool_goes_and_a_pressed_one_shrinks() {
        assert_eq!(snapshots_to_keep(true, false), Some(0));
        assert_eq!(snapshots_to_keep(true, true), Some(0));
        assert_eq!(snapshots_to_keep(false, true), Some(POOL_PRESSURED_KEPT));
        assert_eq!(snapshots_to_keep(false, false), None);
    }
}

const NOT_WATCHED: u8 = 2;
/// Watched, not by the kernel but by the guards, when last asked about.
const GUARDED: u8 = 3;

// Fixed-size equality compiles to two SIMD comparisons on Windows x64.
// Only the first or last unequal chunk needs a byte-wise search.
const DIFF_CHUNK: usize = 32;

/// Where `a` and `b` first differ within their common length.
fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    let (offset, a, b) = match a_chunks.iter().zip(b_chunks).position(|(x, y)| x != y) {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (len - a_tail.len(), a_tail, b_tail),
    };
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| offset + i)
}

/// Where `a` and `b` last differ within their common length.
fn last_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(len - a_tail.len() + i);
    }
    let chunk = a_chunks.iter().zip(b_chunks).rposition(|(x, y)| x != y)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|i| chunk * DIFF_CHUNK + i)
}

#[cfg(test)]
mod difference_tests {
    use super::{first_difference, last_difference};

    /// The chunk searches agree with a byte-wise scan across chunk boundaries.
    #[test]
    fn differences_are_found_as_byte_by_byte() {
        let base: Vec<u8> = (0..98u32).map(|i| (i * 7 + 3) as u8).collect();
        for len in [0, 1, 31, 32, 33, 63, 64, 65, 97] {
            let a = &base[1..1 + len];
            let same = a.to_vec();
            assert_eq!(first_difference(&same, a), None);
            assert_eq!(last_difference(&same, a), None);
            for at in 0..len {
                for other in at..len {
                    let mut b = a.to_vec();
                    b[at] ^= 0x80;
                    b[other] ^= 0x01;
                    let first = a.iter().zip(&b).position(|(x, y)| x != y);
                    let last = a.iter().zip(&b).rposition(|(x, y)| x != y);
                    assert_eq!(first_difference(a, &b), first, "{len} {at} {other}");
                    assert_eq!(last_difference(a, &b), last, "{len} {at} {other}");
                }
            }
        }
    }

    #[test]
    fn differences_ignore_bytes_past_the_shorter_slice() {
        let a = [0; 65];
        let mut b = [0; 67];
        b[65] = 1;
        assert_eq!(first_difference(&a, &b), None);
        assert_eq!(last_difference(&b, &a), None);
        b[32] = 1;
        b[64] = 1;
        assert_eq!(first_difference(&b, &a), Some(32));
        assert_eq!(last_difference(&a, &b), Some(64));
    }
}

/// The unit shader writes are looked for and put back in.
const PIECE: usize = 64 << 10;

/// Calls `f` with `[from, to)` cut at multiples of [`PIECE`].
fn for_pieces_of(from: usize, to: usize, mut f: impl FnMut(usize, usize)) {
    let mut at = from;
    while at < to {
        let next = ((at / PIECE + 1) * PIECE).min(to);
        f(at, next);
        at = next;
    }
}

/// Copies `len` bytes, on several threads if they are many: a snapshot of
/// the world's big heap is 100-170 MB per submission, 2-4 GB a frame, and
/// one thread copies some 8 GB/s.
///
/// # Safety
/// Both ranges are valid for `len` bytes and do not overlap.
unsafe fn copy_wide(src: *const u8, dst: *mut u8, len: usize) {
    const PER_THREAD: usize = 16 << 20;
    let threads = (len / PER_THREAD).clamp(1, 6);
    if threads == 1 {
        // SAFETY: the caller's.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
        return;
    }
    let (src, dst, each) = (src as usize, dst as usize, len.div_ceil(threads));
    std::thread::scope(|s| {
        for i in 0..threads {
            let at = (i * each).min(len);
            let n = each.min(len - at);
            s.spawn(move || {
                // SAFETY: a part of the caller's ranges.
                unsafe { std::ptr::copy_nonoverlapping((src + at) as *const u8, (dst + at) as *mut u8, n) };
            });
        }
    });
}

/// Whether the snapshots of a submission's shader-written ranges, and the
/// compare that finds what the shaders wrote, run on several threads
/// across ranges (`VICTORY_WIDE_BACK=1`; off by default).
///
/// Both ran range by range on the submitting thread, a range on several
/// threads only if it was 16 MiB or more. The ranges left on the CPU's side
/// since the big buffers went to the card are small and many: in run 86,
/// 7,024 declared ranges a frame, 375 MB of them compared after the card
/// ran in 563 pieces of work, none of 16 MiB: 51 ms a frame of snapshots
/// and 35 ms of comparing, one thread, bound by one core's memory speed.
///
/// With the switch a submission's snapshots are noted as it is prepared
/// and taken together when its refreshes are done, just before it goes to
/// the card ([`take_snapshots`]), and the compares of everything declared
/// run together after the card ([`find_all`]), both cut into pieces of
/// work of about 1 MiB for a few threads that are kept ([`wide`]). The
/// bytes taken and the bytes compared are the same ones: a range's bytes
/// cannot change between the moment it is declared and the end of the
/// preparing (a declared range is left alone by every refresh, the title's
/// own copies write title memory and not the copy, and the card runs the
/// lists only afterwards).
pub(crate) fn wide_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default; `VICTORY_WIDE_BACK=0` turns it off.
    *ON.get_or_init(|| std::env::var_os("VICTORY_WIDE_BACK").is_none_or(|v| v != "0"))
}

type Job = Box<dyn FnOnce() + Send>;

/// Threads kept for [`wide`]: what they are to do, and the word that there
/// is something.
struct Workers {
    /// Each job with the number of the call of [`wide`] it belongs to.
    jobs: Mutex<std::collections::VecDeque<(u64, Job)>>,
    more: std::sync::Condvar,
    /// How many jobs there are, for [`spin`].
    there: std::sync::atomic::AtomicUsize,
    /// How many [`Hot`] stand: while one does, an idle helper waits awake
    /// ([`passes_hot_us`]).
    hot: std::sync::atomic::AtomicUsize,
    /// [`crate::host::now_us`] of the last job begun or ended, or of the last
    /// [`hot`] (with [`passes_hot_us`]).
    busy_at: AtomicU64,
    /// Wakes the helpers are to pass on ([`chain`]).
    owed: std::sync::atomic::AtomicUsize,
}

/// Waits awake until `there` says so, `VICTORY_WIDE_SPIN` microseconds at
/// most (0, the default: not at all): asleep, a thread is woken in 50 us and
/// more, 95 times a frame.
fn spin(there: impl Fn() -> bool) {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("VICTORY_WIDE_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    // Diagnostics: on (50 us, or the variable's value) and off while the
    // title runs (`VICTORY_AB=<s>,VICTORY_WIDE_SPIN`).
    #[cfg(feature = "diagnostics")]
    let most = match crate::ab::pick("VICTORY_WIDE_SPIN") {
        Some(true) => most.max(50),
        Some(false) => 0,
        None => most,
    };
    if most == 0 {
        return;
    }
    let began = std::time::Instant::now();
    while !there() && (began.elapsed().as_micros() as u64) < most {
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
}

/// How many threads are kept for [`wide`]: a quarter of the logical
/// processors, 2 to 6 (4 on the 7700's 16), unless `VICTORY_WIDE_THREADS`
/// says: a number (1 to 32), or `auto38` for three eighths of them, 2 to 8
/// (6 on 16), as upstream has it now (trustno1-coder/VIctory-NVIDIA 64d4931:
/// with 8 on its PC the opening's cutscenes had 13 seconds of 256 at 40 ms a
/// frame or more in place of 28, and a stretch that streams a scene in 38.9
/// ms a frame in place of 41.6; gameplay not measured). Unset, with
/// `VICTORY_SIZE_FROM_PC`: half the physical cores, 1 to 12 (`host::pc`,
/// after stellarr-studio/kelvaroq's launcher). Read once: the
/// threads are made once, so `VICTORY_AB` cannot change it.
fn wide_threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let asked = std::env::var("VICTORY_WIDE_THREADS").ok();
        // Unset, with `VICTORY_SIZE_FROM_PC`: half the physical cores (`host::pc`).
        let from_pc = if asked.is_none() { crate::host::pc::wide_threads() } else { None };
        let n = from_pc.unwrap_or_else(|| threads_of(asked.as_deref(), std::thread::available_parallelism().ok().map(|n| n.get())));
        if asked.is_some() {
            tracing::info!(n, asked, "threads kept for refreshes on several threads (VICTORY_WIDE_THREADS)");
        }
        n
    })
}

/// [`wide_threads`] for the variable's text `asked`, with `logical` logical
/// processors (`None`: not known).
fn threads_of(asked: Option<&str>, logical: Option<usize>) -> usize {
    let quarter = || logical.map_or(4, |n| n / 4).clamp(2, 6);
    match asked.map(str::trim) {
        Some("auto38") => logical.map_or(4, |n| n * 3 / 8).clamp(2, 8),
        Some(n) => n.parse::<usize>().map_or_else(|_| quarter(), |n| n.clamp(1, 32)),
        None => quarter(),
    }
}

/// `VICTORY_PASSES_HOT` microseconds (0, the default: off; with `VICTORY_AB`
/// naming it, 200 or the variable's value, and 0): while a submission is
/// prepared ([`hot`], from the start of its asking to its end) the helpers
/// are woken at its start, and an idle one waits awake for the next job, up
/// to this long after the last job or the start, instead of sleeping, and
/// gives way to other threads of its processor now and then (`yield_now`).
/// A call of [`wide`] then finds them awake, and their waking overlaps the
/// submission's asking. Only when the helpers start changes, not what they
/// do. Between submissions they sleep as before.
///
/// Upstream trustno1-coder/VIctory-NVIDIA `VICTORY_PASSES_HOT` (shadow.rs
/// `passes_hot_us`, `hot`; off there too). Measured there with `1` (RTX 4090,
/// Ryzen 9 7950X3D, the walking route of the first boat mission at the 30
/// fps cap): the longest frame walking 525 -> 145 ms, 29.1 -> 29.3 fps. In
/// its `pass_overhead` bench 2000 cut a call's cost beyond its work from 18
/// to 3 us on an idle machine, but with more threads busy than processors
/// (40 on 32) it grew from 28 to 119 us: spinning helpers take processors
/// the submitting thread and the title need. The title keeps some 8.5 of
/// the 7700's cores busy.
fn passes_hot_us() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("VICTORY_PASSES_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    #[cfg(feature = "diagnostics")]
    let most = match crate::ab::pick("VICTORY_PASSES_HOT") {
        Some(true) if most == 0 => 200,
        Some(true) => most,
        Some(false) => 0,
        None => most,
    };
    most
}

/// While held, the helpers of [`wide`] are kept awake ([`passes_hot_us`]).
pub(crate) struct Hot(bool);

/// Keeps the helpers awake for a while ([`passes_hot_us`]): taken where a
/// submission's preparing begins, dropped where it ends.
pub(crate) fn hot() -> Hot {
    if passes_hot_us() == 0 {
        return Hot(false);
    }
    let workers = workers();
    workers.busy_at.store(crate::host::now_us(), Ordering::Relaxed);
    if workers.hot.fetch_add(1, Ordering::AcqRel) == 0 {
        // Woken now, they are awake when the first call comes.
        let _queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
        workers.more.notify_all();
        #[cfg(feature = "diagnostics")]
        HELPERS[0].fetch_add(1, Ordering::Relaxed);
    }
    Hot(true)
}

impl Drop for Hot {
    fn drop(&mut self) {
        if self.0 {
            workers().hot.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// With [`hot`]: whether an idle helper is to stay awake.
fn stay_awake(workers: &Workers) -> bool {
    let most = passes_hot_us();
    most != 0
        && workers.hot.load(Ordering::Acquire) > 0
        && crate::host::now_us().saturating_sub(workers.busy_at.load(Ordering::Relaxed)) < most
}

/// Whether the caller of [`wide`] wakes one helper and each helper woken
/// wakes the next while jobs are left, instead of the caller making a wake
/// call for each helper (`VICTORY_WIDE_CHAIN=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs).
///
/// A wake of a sleeping helper is a system call on the waking thread: up to
/// four of them on the submitting thread at each of some 64 calls a frame;
/// chained, one, and the others are made by helpers, each as it starts its
/// job (wakes were 2.4% of the submitting thread's samples in upstream
/// trustno1-coder 8c1fa5d's profile y-prof60, before it woke only as many as
/// there are jobs; research `docs/cpu-research/03-blueyes-4gb.md` item 6).
/// What a helper does is the same; the last helpers start a wake later.
fn chain() -> bool {
    crate::asked!("VICTORY_WIDE_CHAIN")
}

/// Whether a helper of [`wide_each`] that finds itself on the other half of
/// the core its caller runs on takes no more items (`VICTORY_HELPER_OFF_SIBLING=1`;
/// off by default; with `VICTORY_AB` naming it, on and off while the title
/// runs). The caller does what is left. Two threads of one core share its
/// caches and load ports: a helper copying memory beside the submitting
/// thread slows it down, which the join then waits for. Where the caller
/// runs is looked at when the call begins (it moves among the title's
/// processors), where the helper runs before each item. Research
/// `docs/cpu-research/11-thread-pools.md` section 5; not measured anywhere.
fn off_sibling() -> bool {
    crate::asked!("VICTORY_HELPER_OFF_SIBLING")
}

/// Since the last frame line: helpers woken at a submission's start
/// ([`hot`]), wakes passed on by helpers ([`chain`]), items left to the
/// caller by a helper on its core's other half ([`off_sibling`]).
#[cfg(feature = "diagnostics")]
static HELPERS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`HELPERS`], taken, with what the switches are now: helpers kept,
/// [`passes_hot_us`], [`chain`], [`off_sibling`].
#[cfg(feature = "diagnostics")]
pub(crate) fn helper_stats() -> ([u64; 3], usize, u64, bool, bool) {
    ([0, 1, 2].map(|i| HELPERS[i].swap(0, Ordering::Relaxed)), wide_threads(), passes_hot_us(), chain(), off_sibling())
}

/// Whether a caller of [`wide`] that has run out of work takes only its own
/// call's jobs from the queue (`VICTORY_WIDE_OWN`, on; `0`: any job, as
/// before).
///
/// The queue is the relay thread's too (its compares of what shaders wrote,
/// `find_all`, and its merges), and a submission's refreshes call [`wide`]
/// again inside a job (`take_all`'s pieces). A submitting thread that took any
/// job ran the relay's copy-back work in the middle of its own preparing, and
/// an inner call could run an outer call's long job before it returned
/// (Victory-Blueyes caada68: a caller runs its own jobs only; research
/// 2026-11-28, `docs/cpu-research.md`). The helpers still take every job.
fn own_only() -> bool {
    crate::toggled!("VICTORY_WIDE_OWN")
}

/// How long a caller of [`wide`] waits awake for the last of its jobs before
/// it sleeps: `VICTORY_WIDE_WAIT_SPIN` microseconds (0, the default: it sleeps
/// at once; with `VICTORY_AB` naming it, 50 or the variable's value, and 0).
///
/// Only the caller waits so, and on a counter of its own: the older
/// `VICTORY_WIDE_SPIN` also keeps the helpers awake, and the caller polled
/// the lock every finishing job takes (El1xr 65acbc8a: a caller's wait of 50
/// microseconds, +1.4 fps there). A sleeping caller is woken in 50
/// microseconds and more, some 64 times a frame.
fn wait_spin() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("VICTORY_WIDE_WAIT_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    #[cfg(feature = "diagnostics")]
    let most = match crate::ab::pick("VICTORY_WIDE_WAIT_SPIN") {
        Some(true) if most == 0 => 50,
        Some(true) => most,
        Some(false) => 0,
        None => most,
    };
    most
}

/// For [`wide_each`]: `VICTORY_WIDE_PROBE_US` microseconds (0, the default:
/// not at all; with `VICTORY_AB` naming it, 100 or the variable's value, and
/// 0) of the items the caller does alone before it wakes any helper; if they
/// are all done by then, no helper is woken and nothing is waited for.
///
/// A submission's refreshes are some 64 calls a frame; most hold a few items
/// known to copy nothing, and each call paid the helpers' wake and the join
/// (Kemerd/VIctory-NVIDIA-RT `VICTORY_REFRESH_PROBE_US`: 38-40 flushes a frame
/// at 0.27 ms each, the cost the wake and join, not the memory).
fn probe_us() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("VICTORY_WIDE_PROBE_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    #[cfg(feature = "diagnostics")]
    let most = match crate::ab::pick("VICTORY_WIDE_PROBE_US") {
        Some(true) if most == 0 => 100,
        Some(true) => most,
        Some(false) => 0,
        None => most,
    };
    most
}

/// Whether [`wide_each`]'s caller takes its items from the back while the
/// helpers take theirs from the front (`VICTORY_WIDE_TWO_ENDS=1`; off by
/// default; with `VICTORY_AB` naming it, on and off while the title runs).
///
/// The callers put their longest items first (the textures of a refresh,
/// largest first): the caller took the first, the longest, and the join
/// waited for it while the helpers had finished the short ones
/// (ReZOnGithub/VIctory-lap 6a3fef39, `VICTORY_WIDE_TWO_ENDS`).
fn two_ends() -> bool {
    crate::asked!("VICTORY_WIDE_TWO_ENDS")
}

/// Since the last frame-rate line, of the calls of [`wide`] made by a thread
/// that counts them ([`Counted`], the submitting thread while it prepares):
/// calls, nanoseconds waited for helpers after the caller had nothing left to
/// do, the longest such wait in microseconds, waits over 100 microseconds,
/// other callers' jobs the caller ran, calls of [`wide_each`] done by the
/// caller alone ([`probe_us`]).
#[cfg(feature = "diagnostics")]
static WAITS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

thread_local! {
    /// Whether this thread's calls of [`wide`] count in [`WAITS`].
    static COUNTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While it lives, the calling thread's waits for helpers count on the frame
/// line ([`waits`]).
pub(crate) struct Counted(bool);

impl Counted {
    pub(crate) fn here() -> Counted {
        Counted(COUNTED.with(|c| c.replace(true)))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        COUNTED.with(|c| c.set(self.0));
    }
}

/// [`WAITS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn waits() -> [u64; 6] {
    [0, 1, 2, 3, 4, 5].map(|i| WAITS[i].swap(0, Ordering::Relaxed))
}

/// What the switches of [`wide`] are now, for the frame line: callers run
/// their own jobs only, the caller from the back, the probe and the caller's
/// spin in microseconds.
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_settings() -> (bool, bool, u64, u64) {
    (own_only(), two_ends(), probe_us(), wait_spin())
}

#[cfg(feature = "diagnostics")]
fn counted(i: usize, n: u64) {
    if COUNTED.with(std::cell::Cell::get) {
        if i == 2 {
            WAITS[2].fetch_max(n, Ordering::Relaxed);
        } else {
            WAITS[i].fetch_add(n, Ordering::Relaxed);
        }
    }
}

fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        jobs: Mutex::new(std::collections::VecDeque::new()),
        more: std::sync::Condvar::new(),
        there: std::sync::atomic::AtomicUsize::new(0),
        hot: std::sync::atomic::AtomicUsize::new(0),
        busy_at: AtomicU64::new(0),
        owed: std::sync::atomic::AtomicUsize::new(0),
    });
    STARTED.call_once(|| {
        for i in 0..wide_threads() {
            let _ = std::thread::Builder::new().name(format!("victory-wide-{i}")).spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-wide");
                let workers = WORKERS.get().expect("made above");
                loop {
                    let job = 'found: loop {
                        // A little while awake first: the next work comes
                        // within microseconds more often than not.
                        spin(|| workers.there.load(Ordering::Acquire) > 0);
                        // While a submission is prepared: awake until work
                        // comes ([`passes_hot_us`]).
                        let mut turns = 0u32;
                        while workers.there.load(Ordering::Acquire) == 0 && stay_awake(workers) {
                            for _ in 0..32 {
                                std::hint::spin_loop();
                            }
                            turns = turns.wrapping_add(1);
                            if turns.is_multiple_of(16) {
                                std::thread::yield_now();
                            }
                        }
                        let mut jobs = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some((_, job)) = jobs.pop_front() {
                                workers.there.fetch_sub(1, Ordering::AcqRel);
                                break 'found job;
                            }
                            if stay_awake(workers) {
                                // (The lock let go: round again, awake.)
                                break;
                            }
                            jobs = workers.more.wait(jobs).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    // The next helper woken while jobs are left ([`chain`]).
                    if workers.owed.load(Ordering::Relaxed) > 0 {
                        if workers.there.load(Ordering::Acquire) == 0 {
                            workers.owed.store(0, Ordering::Relaxed);
                        } else if workers.owed.fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() {
                            workers.more.notify_one();
                            #[cfg(feature = "diagnostics")]
                            HELPERS[1].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    // (`VICTORY_HELPER_PRIORITY` and `VICTORY_HELPER_CPUS`
                    // may change while the title runs: they are seen to
                    // before each job.)
                    crate::cores::helper_priority_now();
                    crate::cores::helper_place_now(i);
                    let hot = passes_hot_us() > 0;
                    if hot {
                        workers.busy_at.store(crate::host::now_us(), Ordering::Relaxed);
                    }
                    let _working = crate::timeline::span("a job for another thread");
                    job();
                    if hot {
                        workers.busy_at.store(crate::host::now_us(), Ordering::Relaxed);
                    }
                }
            });
        }
    });
    workers
}

/// The jobs of one call of [`wide`] not done yet, and the word that they are.
struct Left {
    n: std::sync::atomic::AtomicUsize,
    lock: Mutex<()>,
    done: std::sync::Condvar,
}

impl Left {
    /// One job is done.
    fn one(&self) {
        if self.n.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Under the lock: the caller looks at the count under it before
            // it sleeps, so the word cannot come between the two.
            let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.done.notify_all();
        }
    }
}

/// A call of [`wide`] whose jobs are on the queue ([`Spread::start`]); its
/// caller may do other work before [`Spread::finish`].
struct Spread {
    call: u64,
    left: Arc<Left>,
}

impl Spread {
    /// Queues `jobs` (two or more) and wakes helpers for them: one for each
    /// job beyond the `caller_takes` the caller does itself, at most all of
    /// them. All were woken for every call (4 for 2 jobs), and those that
    /// found nothing went back to sleep; a helper busy meanwhile looks at the
    /// queue before it sleeps again, and the caller takes what nobody took.
    fn start(jobs: Vec<Job>, caller_takes: usize) -> Spread {
        static CALLS: AtomicU64 = AtomicU64::new(1);
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        let workers = workers();
        let wake = jobs.len().saturating_sub(caller_takes).min(wide_threads());
        let left = Arc::new(Left {
            n: std::sync::atomic::AtomicUsize::new(jobs.len()),
            lock: Mutex::new(()),
            done: std::sync::Condvar::new(),
        });
        {
            let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
            for job in jobs {
                let left = left.clone();
                workers.there.fetch_add(1, Ordering::AcqRel);
                queue.push_back((
                    call,
                    Box::new(move || {
                        job();
                        left.one();
                    }),
                ));
            }
        }
        if wake > 1 && chain() {
            // One now; each helper that takes a job wakes the next.
            workers.owed.fetch_add(wake - 1, Ordering::AcqRel);
            workers.more.notify_one();
        } else if wake >= wide_threads() {
            workers.more.notify_all();
        } else {
            (0..wake).for_each(|_| workers.more.notify_one());
        }
        Spread { call, left }
    }

    /// Runs the call's jobs no helper has taken (with [`own_only`] off, any
    /// job), then waits for the rest.
    fn finish(self) {
        let workers = workers();
        let own = own_only();
        loop {
            let job = {
                let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
                let at = if own { queue.iter().position(|(call, _)| *call == self.call) } else { (!queue.is_empty()).then_some(0) };
                at.and_then(|at| queue.remove(at))
            };
            match job {
                Some((_call, job)) => {
                    workers.there.fetch_sub(1, Ordering::AcqRel);
                    #[cfg(feature = "diagnostics")]
                    if _call != self.call {
                        counted(4, 1);
                    }
                    job()
                }
                None => break,
            }
        }
        if self.left.n.load(Ordering::Acquire) == 0 {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        let most = wait_spin();
        if most > 0 {
            let spun = std::time::Instant::now();
            while self.left.n.load(Ordering::Acquire) > 0 && (spun.elapsed().as_micros() as u64) < most {
                for _ in 0..16 {
                    std::hint::spin_loop();
                }
            }
        }
        // The older spin, which keeps the helpers awake too.
        spin(|| self.left.n.load(Ordering::Acquire) == 0);
        let mut held = self.left.lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.left.n.load(Ordering::Acquire) > 0 {
            held = self.left.done.wait(held).unwrap_or_else(|e| e.into_inner());
        }
        drop(held);
        #[cfg(feature = "diagnostics")]
        {
            let waited = began.elapsed().as_nanos() as u64;
            counted(1, waited);
            counted(2, waited / 1000);
            counted(3, u64::from(waited > 100_000));
        }
    }
}

/// Runs `jobs` on the kept threads and on this one, and returns when all
/// of them are done. The jobs copy and compare memory; they do not panic.
fn wide(jobs: Vec<Job>) {
    if jobs.len() < 2 {
        for job in jobs {
            job();
        }
        return;
    }
    let _wide = crate::timeline::span("work spread over threads");
    #[cfg(feature = "diagnostics")]
    counted(0, 1);
    Spread::start(jobs, 1).finish();
}

/// [`wide`], for the host's own work on host copies (a submission's
/// refreshes, the merge of what shaders wrote to card copies).
pub(crate) fn wide_run(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(jobs);
}

/// Calls `work` with every number under `n`, on the kept threads and on
/// this one, the next number to whichever is free: for thousands of small
/// pieces of work, where a job each ([`wide`]) is mostly the jobs' queue.
/// Callers put their longest items first ([`two_ends`]).
pub(crate) fn wide_each(n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    // The next item from the front, or from the back, of those not taken
    // yet: [front, end) as end << 32 | front.
    fn take(ends: &AtomicU64, back: bool) -> Option<usize> {
        let mut now = ends.load(Ordering::Relaxed);
        loop {
            let (front, end) = (now & 0xffff_ffff, now >> 32);
            if front >= end {
                return None;
            }
            let (next, i) = if back { ((end - 1) << 32 | front, end - 1) } else { (end << 32 | (front + 1), front) };
            match ends.compare_exchange_weak(now, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some(i as usize),
                Err(seen) => now = seen,
            }
        }
    }
    let threads = (wide_threads() + 1).min(n);
    if threads < 2 {
        (0..n).for_each(work);
        return;
    }
    let ends = Arc::new(AtomicU64::new((n as u64) << 32));
    let work = Arc::new(work);
    // The caller alone first, for a little while ([`probe_us`]).
    let probe = probe_us();
    if probe > 0 {
        let began = std::time::Instant::now();
        while (began.elapsed().as_micros() as u64) < probe {
            match take(&ends, false) {
                Some(i) => work(i),
                None => {
                    #[cfg(feature = "diagnostics")]
                    counted(5, 1);
                    return;
                }
            }
        }
    }
    let _wide = crate::timeline::span("work spread over threads");
    #[cfg(feature = "diagnostics")]
    counted(0, 1);
    let back = two_ends();
    let helpers = if back { threads - 1 } else { threads };
    // The caller's core, which a helper keeps off ([`off_sibling`]; none:
    // `u32::MAX`). A loop job the caller runs itself never stops so.
    let apart = off_sibling();
    let caller = if apart { crate::cores::core_now() } else { u32::MAX };
    let callers = std::thread::current().id();
    let jobs = (0..helpers)
        .map(|_| {
            let (ends, work) = (ends.clone(), work.clone());
            Box::new(move || {
                loop {
                    if caller != u32::MAX && std::thread::current().id() != callers && crate::cores::core_now() == caller {
                        #[cfg(feature = "diagnostics")]
                        HELPERS[2].fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                    let Some(i) = take(&ends, false) else {
                        break;
                    };
                    work(i);
                }
            }) as Job
        })
        .collect();
    if !back {
        Spread::start(jobs, 1).finish();
    } else {
        let spread = Spread::start(jobs, 0);
        while let Some(i) = take(&ends, true) {
            work(i);
        }
        spread.finish();
    }
    // What helpers on the caller's core left ([`off_sibling`]), if every
    // loop job was taken by one: done here.
    if apart {
        while let Some(i) = take(&ends, false) {
            work(i);
        }
    }
}

/// A call of [`wide_each`] begun and not waited for ([`wide_each_begun`]):
/// its items are on the helpers' queue and the caller goes on with other
/// work. [`Begun::finish`] (or dropping it) does the items no helper has
/// taken and waits for the rest; until then nothing the items write may be
/// read, nor anything they read written.
///
/// `wide_each` forks and joins: some 64 flushes of refreshes a frame each
/// woke the helpers and waited for the last item, the longest deciding
/// (Victory-Blueyes fm14: 7.6 ms a frame of such waiting). RPCS3's DMA
/// offload thread takes copies off the thread that records and is waited for
/// once, before the submit (`rsx::dma_manager::sync`, VKGSRender.cpp
/// `close_and_submit_command_buffer`); research 2026-11-28,
/// `docs/cpu-research/16-emulator-mirrors.md` design 1.
///
/// An item may spread work of its own ([`wide_each`] inside it: `take_all`'s
/// pieces, a texture's bands with `VICTORY_TEXTURE_PIECES`), on a helper or on
/// the thread that finishes: that inner call is joined as always, and with
/// [`own_only`] its caller takes only that call's jobs, never another item
/// of this one (the texture bands need that, and are off without it).
pub(crate) struct Begun {
    spread: Option<Spread>,
    ends: Arc<AtomicU64>,
    work: Arc<dyn Fn(usize) + Send + Sync>,
}

/// [`wide_each`], begun: every item to the helpers (the caller is not
/// there to take any until [`Begun::finish`]), nothing waited for. With
/// [`two_ends`] the caller takes its items from the back when it finishes.
/// No probe ([`probe_us`]): the point is that the caller goes on.
pub(crate) fn wide_each_begun(n: usize, work: impl Fn(usize) + Send + Sync + 'static) -> Begun {
    let ends = Arc::new(AtomicU64::new((n as u64) << 32));
    let work: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(work);
    if n == 0 {
        return Begun { spread: None, ends, work };
    }
    #[cfg(feature = "diagnostics")]
    counted(0, 1);
    let jobs = (0..wide_threads().min(n))
        .map(|_| {
            let (ends, work) = (ends.clone(), work.clone());
            Box::new(move || {
                while let Some(i) = next_item(&ends, false) {
                    work(i);
                }
            }) as Job
        })
        .collect();
    Begun { spread: Some(Spread::start(jobs, 0)), ends, work }
}

/// [`wide_each`]'s next item from the front, or from the back, of those not
/// taken yet: [front, end) as end << 32 | front.
fn next_item(ends: &AtomicU64, back: bool) -> Option<usize> {
    let mut now = ends.load(Ordering::Relaxed);
    loop {
        let (front, end) = (now & 0xffff_ffff, now >> 32);
        if front >= end {
            return None;
        }
        let (next, i) = if back { ((end - 1) << 32 | front, end - 1) } else { (end << 32 | (front + 1), front) };
        match ends.compare_exchange_weak(now, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Some(i as usize),
            Err(seen) => now = seen,
        }
    }
}

impl Begun {
    /// Whether every item is done already (nothing would be waited for).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn done(&self) -> bool {
        self.spread.as_ref().is_none_or(|s| s.left.n.load(Ordering::Acquire) == 0)
    }

    /// The items no helper has taken, here, and then the wait for the rest.
    pub(crate) fn finish(mut self) {
        self.join();
    }

    fn join(&mut self) {
        let Some(spread) = self.spread.take() else {
            return;
        };
        let _waiting = crate::timeline::span("work handed to threads, waited for");
        let back = two_ends();
        while let Some(i) = next_item(&self.ends, back) {
            (self.work)(i);
        }
        spread.finish();
    }
}

impl Drop for Begun {
    /// Never left running: whoever drops it waits as [`Begun::finish`] does.
    fn drop(&mut self) {
        self.join();
    }
}

#[cfg(test)]
mod begun_tests {
    use super::{wide_each, wide_each_begun};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A begun call's items are each done once, whatever spread work the
    /// caller does meanwhile; finishing or dropping it waits for all; two
    /// stand at once, from several callers, with calls nested in items.
    #[test]
    fn begun_items_are_done_once_and_waited_for() {
        let callers: Vec<_> = (0..3)
            .map(|c| {
                std::thread::spawn(move || {
                    for round in 0..50 {
                        let n = [0, 1, 2, 3, 17, 300][(round + c) % 6];
                        let seen: Arc<Vec<AtomicUsize>> = Arc::new((0..2 * n).map(|_| AtomicUsize::new(0)).collect());
                        let (a, b) = (seen.clone(), seen.clone());
                        let first = wide_each_begun(n, move |i| {
                            if i % 5 == 0 {
                                let a = a.clone();
                                wide_each(3, move |k| {
                                    if k == 0 {
                                        a[i].fetch_add(1, Ordering::Relaxed);
                                    }
                                });
                            } else {
                                a[i].fetch_add(1, Ordering::Relaxed);
                            }
                        });
                        let other = Arc::new(AtomicUsize::new(0));
                        let o = other.clone();
                        wide_each(40, move |_| {
                            o.fetch_add(1, Ordering::Relaxed);
                        });
                        assert_eq!(other.load(Ordering::Relaxed), 40);
                        let second = wide_each_begun(n, move |i| {
                            b[n + i].fetch_add(1, Ordering::Relaxed);
                        });
                        if round % 2 == 0 {
                            second.finish();
                            first.finish();
                        } else {
                            drop(first);
                            drop(second);
                        }
                        assert!(seen.iter().all(|s| s.load(Ordering::Relaxed) == 1), "caller {c}, {n} items");
                    }
                })
            })
            .collect();
        callers.into_iter().for_each(|c| c.join().unwrap());
    }
}

/// About this many bytes to a piece of work for [`wide`].
const WIDE_JOB: usize = 1 << 20;

/// With [`wide_back`]: the snapshots noted while a submission is prepared
/// (from, to, bytes), taken by [`take_snapshots`].
static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// With [`wide_back`], when a submission's refreshes are done and before
/// its lists go to the card: takes the snapshots [`Shadow::writing`] noted.
/// Nothing to do without the switch.
pub(crate) fn take_snapshots() {
    let snaps = std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner()));
    if snaps.is_empty() {
        return;
    }
    wide(copy_jobs(snaps));
}

/// `copies` (from, to, bytes) as pieces of work of about [`WIDE_JOB`]
/// bytes each: long ones cut, short ones together.
fn copy_jobs(copies: Vec<(usize, usize, usize)>) -> Vec<Job> {
    copy_jobs_with(copies, false)
}

/// [`copy_jobs`]; `streamed`: by [`crate::safecopy::stream_copy`], each
/// piece of work with its own fence at the end ([`job_groups`]).
fn copy_jobs_with(copies: Vec<(usize, usize, usize)>, streamed: bool) -> Vec<Job> {
    job_groups(copies, streamed)
        .into_iter()
        .map(|group| -> Job {
            Box::new(move || {
                for (src, dst, len) in group {
                    // SAFETY: the caller's ranges: a host copy's mapping and
                    // its snapshot, which do not overlap.
                    unsafe {
                        if streamed {
                            crate::safecopy::stream_copy(dst as *mut u8, src as *const u8, len);
                        } else {
                            std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len);
                        }
                    }
                }
                if streamed {
                    crate::safecopy::stream_fence();
                }
            })
        })
        .collect()
}

/// The copies of each piece of work of [`copy_jobs_with`]: long ones cut,
/// short ones together; `streamed`: a long one cut where its destination is
/// on a line of 64 bytes, and the piece of work ends there, so that no two
/// threads write parts of one line of write-combined memory there.
fn job_groups(copies: Vec<(usize, usize, usize)>, streamed: bool) -> Vec<Vec<(usize, usize, usize)>> {
    let mut groups = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut bytes = 0;
    for (src, dst, len) in copies {
        let mut at = 0;
        while at < len {
            let mut n = (WIDE_JOB - bytes).min(len - at);
            let cut = streamed && n < len - at;
            if cut {
                let (from, end) = (dst + at, dst + at + n);
                n = if end & !63 > from { (end & !63) - from } else { (end.next_multiple_of(64) - from).min(len - at) };
            }
            group.push((src + at, dst + at, n));
            at += n;
            bytes += n;
            if bytes >= WIDE_JOB || cut {
                groups.push(std::mem::take(&mut group));
                bytes = 0;
            }
        }
    }
    if !group.is_empty() {
        groups.push(group);
    }
    groups
}

/// With [`wide_back`]: for each of `work` (a copy not in the card's memory
/// and a range `[address, end)` its shaders may have written, declared and
/// not yet done), the 64 KiB pieces that differ from the snapshot, as
/// [`Shadow::copy_back_with`] takes them; found on several threads.
pub(crate) fn find_all(work: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let scans = work
        .iter()
        .map(|(shadow, address, end)| {
            let (from, to) = shadow.inside(*address, end.saturating_sub(*address));
            // The snapshot's memory stays until the range is done with
            // (`copy_back_done`), which comes after this.
            match shadow.before.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(before) => (shadow.data() as usize, before.as_ptr() as usize, shadow.start as usize, from, to),
                None => (0, 0, 0, 0, 0),
            }
        })
        .collect();
    find_pieces(scans)
}

/// For each of `scans` (where a copy's bytes are, where its snapshot's
/// are, the title address the copy starts at, offsets from and to): the
/// 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
/// [`Shadow::differing`] cuts them) of `[from, to)` whose bytes differ, as
/// (offset, bytes) in order. On several threads ([`wide`]), in pieces of
/// work of about [`WIDE_JOB`] bytes that hold whole pieces.
fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    // What a job finds: (which scan, its place among that scan's jobs, the
    // pieces).
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    // A job's part of a scan: the scan, then which and place.
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let found: Arc<Mutex<Found>> = Arc::default();
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<Part>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if group.is_empty() {
            return;
        }
        let found = found.clone();
        jobs.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (data, before, start, from, to, which, place) in group {
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    // SAFETY: inside the copy's mapping and its snapshot
                    // (which holds the copy's bytes at the copy's offsets);
                    // nothing writes either while a submission's results
                    // are compared.
                    let (now, old) = unsafe {
                        (
                            std::slice::from_raw_parts((data + at) as *const u8, n),
                            std::slice::from_raw_parts((before + at) as *const u8, n),
                        )
                    };
                    if now != old {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                mine.push((which, place, pieces));
            }
            found.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
        }));
    };
    let count = scans.len();
    for (which, (data, before, start, from, to)) in scans.into_iter().enumerate() {
        let (mut at, mut place) = (from, 0);
        while at < to {
            // Cut where pieces end, so that every job sees whole pieces.
            let room = (WIDE_JOB - bytes).max(PIECE);
            let mut next = (at + room).min(to);
            if next < to {
                next -= (start + next) % PIECE;
                if next <= at {
                    next = (at + PIECE - (start + at) % PIECE).min(to);
                }
            }
            group.push((data, before, start, at, next, which, place));
            bytes += next - at;
            place += 1;
            at = next;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    wide(jobs);
    let mut found = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    found.sort_unstable_by_key(|f| (f.0, f.1));
    let mut out = vec![Vec::new(); count];
    for (which, _, pieces) in found {
        out[which].extend(pieces);
    }
    out
}

/// Since the last frame-rate line, of the shader-written ranges looked for
/// on the CPU (copies not in the card's memory): bytes snapshotted in
/// windows outside buffers and in title buffers' copies; bytes compared in
/// windows, in buffers' copies, and of those in copies of 1 MiB or more;
/// ranges compared in windows and in buffers' copies.
static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// For the frame-rate line: where the CPU's search for shader writes goes
/// (per frame). A copy of a title buffer can go to the card's memory,
/// where the card does the search (`VICTORY_CARD_BUFFERS_MIN_MB`); a
/// window outside buffers cannot as the code stands.
pub(crate) fn back_line(frames: f64) {
    let c: Vec<f64> = BACK_CLASS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::info!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (VICTORY_CARD_BUFFERS_MIN_MB=1 would have the card look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

#[cfg(test)]
mod wide_tests {
    use super::{Job, PIECE, WIDE_JOB, copy_jobs, copy_jobs_with, find_pieces, job_groups, threads_of, wide, wide_each};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// `VICTORY_COPY_RUNS_WIDE`: many short copies go wide only with it, and
    /// only when they make two pieces of work at least; long ones as before.
    #[test]
    fn many_short_copies_go_wide_with_the_switch() {
        use super::{WIDE_RUNS, goes_wide};
        assert!(goes_wide(1, (4 << 20) + 1, false));
        assert!(!goes_wide(10_000, 4 << 20, false), "as before without it");
        assert!(goes_wide(WIDE_RUNS, WIDE_JOB + 1, true));
        assert!(!goes_wide(WIDE_RUNS, WIDE_JOB, true), "one piece of work");
        assert!(!goes_wide(WIDE_RUNS - 1, 3 << 20, true));
        assert!(goes_wide(1, (4 << 20) + 1, true));
        // The pieces of work they make: two at least.
        let copies: Vec<(usize, usize, usize)> = (0..WIDE_RUNS).map(|i| (i << 20, (i << 20) + (1 << 30), WIDE_JOB / WIDE_RUNS + 1)).collect();
        assert!(job_groups(copies, false).len() >= 2);
    }

    /// `VICTORY_WIDE_THREADS`: a number, `auto38`, or a quarter as before.
    #[test]
    fn the_helpers_are_as_many_as_asked() {
        assert_eq!(threads_of(None, Some(16)), 4);
        assert_eq!(threads_of(None, Some(24)), 6);
        assert_eq!(threads_of(None, None), 4);
        assert_eq!(threads_of(Some("auto38"), Some(16)), 6);
        assert_eq!(threads_of(Some(" auto38 "), Some(32)), 8);
        assert_eq!(threads_of(Some("auto38"), Some(4)), 2);
        assert_eq!(threads_of(Some("5"), Some(16)), 5);
        assert_eq!(threads_of(Some("0"), Some(16)), 1);
        assert_eq!(threads_of(Some("99"), Some(16)), 32);
        assert_eq!(threads_of(Some("x"), Some(16)), 4);
    }

    /// `wide_each` calls every number under `n` exactly once, also when its
    /// items call it again (a refresh's pieces do), and from several callers
    /// at a time (the submitting thread and the relay share the helpers).
    #[test]
    fn each_number_is_done_once_nested_and_side_by_side() {
        let callers: Vec<_> = (0..3)
            .map(|c| {
                std::thread::spawn(move || {
                    for n in [0usize, 1, 2, 3, 17, 1000] {
                        let seen: Arc<Vec<AtomicUsize>> = Arc::new((0..n * 4).map(|_| AtomicUsize::new(0)).collect());
                        let all = seen.clone();
                        wide_each(n, move |i| {
                            // Every third item spreads four pieces of its own.
                            if (i + c) % 3 == 0 {
                                let inner = all.clone();
                                wide_each(4, move |k| {
                                    inner[i * 4 + k].fetch_add(1, Ordering::Relaxed);
                                });
                            } else {
                                (0..4).for_each(|k| {
                                    all[i * 4 + k].fetch_add(1, Ordering::Relaxed);
                                });
                            }
                        });
                        assert!(seen.iter().all(|s| s.load(Ordering::Relaxed) == 1), "{n} items, caller {c}");
                    }
                })
            })
            .collect();
        callers.into_iter().for_each(|c| c.join().unwrap());
    }

    /// Every job runs once, however many there are, and `wide` returns
    /// only when all have.
    #[test]
    fn all_jobs_run_before_wide_returns() {
        for n in [0usize, 1, 2, 7, 300] {
            let ran = Arc::new(AtomicUsize::new(0));
            let jobs: Vec<Job> = (0..n)
                .map(|i| {
                    let ran = ran.clone();
                    Box::new(move || {
                        ran.fetch_add(i + 1, Ordering::Relaxed);
                    }) as Job
                })
                .collect();
            wide(jobs);
            assert_eq!(ran.load(Ordering::Relaxed), n * (n + 1) / 2, "{n} jobs");
        }
    }

    /// Copies cut into jobs copy every byte once: long ones, short ones
    /// and empty ones.
    #[test]
    fn copies_cut_into_jobs_copy_the_same_bytes() {
        let len = 3 * WIDE_JOB + 12345;
        let src: Vec<u8> = (0..len).map(|i| (i * 31 + i / 977) as u8).collect();
        let mut dst = vec![0u8; len];
        let (s, d) = (src.as_ptr() as usize, dst.as_mut_ptr() as usize);
        // Ranges of the buffer, each to the same offsets of the other.
        let cuts = [0, 1, 1, 4096, 70_000, WIDE_JOB + 3, 2 * WIDE_JOB + 3, 2 * WIDE_JOB + 9, len];
        let copies: Vec<(usize, usize, usize)> = cuts.windows(2).map(|w| (s + w[0], d + w[0], w[1] - w[0])).collect();
        let jobs = copy_jobs(copies);
        assert!(jobs.len() >= 3);
        wide(jobs);
        assert!(src == dst);
    }

    /// Streamed, too, and each long copy is cut where its destination is on
    /// a line of 64 bytes (no two threads write one line).
    #[test]
    fn streamed_copies_cut_into_jobs_copy_the_same_bytes() {
        let len = 3 * WIDE_JOB + 12345;
        let src: Vec<u8> = (0..len).map(|i| (i * 31 + i / 977) as u8).collect();
        let mut dst = vec![0u8; len + 128];
        let (s, d) = (src.as_ptr() as usize, dst.as_mut_ptr() as usize);
        let d = d + (d.wrapping_neg() & 63) + 5;
        let cuts = [0, 1, 1, 4096, 70_000, WIDE_JOB + 3, 2 * WIDE_JOB + 3, 2 * WIDE_JOB + 9, len];
        let copies: Vec<(usize, usize, usize)> = cuts.windows(2).map(|w| (s + w[0], d + w[0], w[1] - w[0])).collect();
        for group in job_groups(copies.clone(), true) {
            let (_, dst, n) = group[group.len() - 1];
            let whole = copies.iter().any(|c| c.1 + c.2 == dst + n);
            assert!(whole || (dst + n) % 64 == 0, "a cut off the line");
        }
        let jobs = copy_jobs_with(copies, true);
        assert!(jobs.len() >= 3);
        wide(jobs);
        let at = d - dst.as_ptr() as usize;
        assert!(src[..] == dst[at..at + len]);
    }

    /// The pieces found on several threads are the ones a walk piece by
    /// piece finds, for copies that start anywhere in a 64 KiB piece of
    /// title memory and ranges that start and end anywhere.
    #[test]
    fn pieces_found_wide_are_those_found_one_by_one() {
        let len = 5 * WIDE_JOB / 2 + 777;
        let old: Vec<u8> = (0..len).map(|i| (i * 7 + i / 513) as u8).collect();
        let mut now = old.clone();
        // Changes: single bytes at piece edges, a run across two pieces,
        // the last byte, and nothing in between.
        for at in [0usize, 1, PIECE - 1, PIECE, 3 * PIECE + 5, WIDE_JOB - 1, WIDE_JOB, WIDE_JOB + PIECE / 2, 2 * WIDE_JOB + 9, len - 1] {
            now[at] ^= 0x5a;
        }
        for byte in &mut now[9 * PIECE - 40..9 * PIECE + 40] {
            *byte ^= 0x01;
        }
        let (data, before) = (now.as_ptr() as usize, old.as_ptr() as usize);
        let mut scans = Vec::new();
        let mut wanted = Vec::new();
        for start in [0usize, 4096, PIECE - 16, 0xd_b790_df00] {
            for (from, to) in [(0, len), (0, 1), (1, 2), (PIECE - 1, PIECE + 1), (3 * PIECE, 3 * PIECE), (12345, len - 1), (WIDE_JOB - 3, 2 * WIDE_JOB + 10)] {
                scans.push((data, before, start, from, to));
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    if now[at..at + n] != old[at..at + n] {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                wanted.push(pieces);
            }
        }
        // A scan of nothing (a range whose snapshot is gone).
        scans.push((0, 0, 0, 0, 0));
        wanted.push(Vec::new());
        assert_eq!(find_pieces(scans), wanted);
    }
}

/// What [`Shadow::copy_back`] does with a piece that differs from the
/// snapshot: `host` is the copy's bytes there, `old` the snapshot's. From
/// the first byte that differs to the last, title memory is read into
/// `title` (scratch, sized to that stretch) by `read` (the stretch's offset
/// in the piece, where to), the GPU's bytes are put in and `host` takes the
/// result. The stretch's offset in the piece and its length if that changed
/// title memory; none if nothing differs or title memory is not there.
/// `runs` takes the runs of the stretch (offsets into `title`, lengths)
/// whose bytes are the GPU's and differ from the title's as read: only
/// those are to be written, so a title write that lands between the read
/// and the write elsewhere in the stretch stays (upstream VIctory #2009).
/// `mask` is scratch.
fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    mask: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<(usize, usize)> {
    runs.clear();
    // From the first byte that differs to the last: title memory is read
    // and written there only (a shader that sets a few words of a piece
    // cost a read, a walk and a write of all 64 KiB of it).
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    // Title memory with the GPU's bytes put in; the copy takes the title's
    // bytes in turn.
    // Without a branch, so the loop runs many bytes at a time: the GPU's
    // byte where the copy's byte is not what it was before the submission
    // and the title left its byte as it was, else the title's. (With the
    // two searches above this was 44 ms a frame for 970 pieces.)
    // Where the shader and the title both changed a byte while the GPU ran,
    // the title's stays: the shader computed its byte from the copy's older
    // data (one cleared a bit of a record the title had already replaced,
    // and copying it back broke the title's object: an access violation
    // through 0xffffffff00000000; PalmVIDev e0b70476, VIctory f39c6c2).
    mask.clear();
    mask.resize(n, 0);
    let mut differs = 0u8;
    for (((t, h), o), m) in title.iter_mut().zip(host.iter_mut()).zip(old).zip(mask.iter_mut()) {
        let gpu = if (*h != *o) & (*t == *o) { 0xffu8 } else { 0 };
        let merged = (*t & !gpu) | (*h & gpu);
        *m = merged ^ *t;
        differs |= *m;
        *t = merged;
        *h = merged;
    }
    if differs == 0 {
        return None;
    }
    if masked_runs() {
        crate::runs::nonzero_into(mask, runs);
        return Some((first, n));
    }
    let mut i = 0;
    while i < n {
        while i < n && mask[i] == 0 {
            i += 1;
        }
        let start = i;
        while i < n && mask[i] != 0 {
            i += 1;
        }
        if i > start {
            runs.push((start, i - start));
        }
    }
    Some((first, n))
}

/// Since the last frame-rate line, of [`Shadow::merge_under_writes`]: pages
/// compared, changed runs put in, and their bytes.
static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether a page the copy took before is read in
/// [`Shadow::merge_under_writes`] only for the 4 KiB parts
/// `crate::watch::parts_written` shows written since, the rest taken from the
/// reference, which holds them already (`VICTORY_UNDER_PARTS=1`, or
/// `VICTORY_SWEEP_LOW=1`; off by default; with `VICTORY_AB` naming it, on and
/// off while the title runs). The journal gives every part when it does not
/// know (and `VICTORY_PAGE_PARTS=0` makes it so); a page never taken is read
/// whole, as before. The same runs either way; less title memory read. From
/// Kemerd/Broadside-RT (`UNDER_PARTS`, dev 9a538ca7, shadow.rs).
fn under_parts() -> bool {
    crate::asked!("VICTORY_UNDER_PARTS") || crate::switch::sweep_low()
}

/// The address ranges `(a, b)` of the maximal runs of set bits of `parts`
/// (bit k is the 4 KiB part at `page * PAGE + k * KERNEL_PAGE`), cut to
/// `[from, to)`, adjacent parts as one range, empty ranges left out.
fn part_ranges(page: usize, parts: u16, from: usize, to: usize) -> Vec<(usize, usize)> {
    let base = page * PAGE;
    let mut ranges = Vec::new();
    let mut k = 0;
    while k < 16 {
        if parts & (1 << k) == 0 {
            k += 1;
            continue;
        }
        let first = k;
        while k < 16 && parts & (1 << k) != 0 {
            k += 1;
        }
        let (a, b) = ((base + first * KERNEL_PAGE).max(from), (base + k * KERNEL_PAGE).min(to));
        if a < b {
            ranges.push((a, b));
        }
    }
    ranges
}

/// Why [`Shadow::merge_under_writes`] last left the caller to wait.
static STALE_WHY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn note_stale(why: usize) {
    STALE_WHY.store(why, Ordering::Relaxed);
}

/// [`STALE_WHY`] in words (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn stale_why() -> &'static str {
    const WHY: [&str; 4] = [
        "the memory is not watched",
        "the journal does not say what was written",
        "more changed runs than a submission sends up",
        "no snapshot",
    ];
    WHY[STALE_WHY.load(Ordering::Relaxed).min(3)]
}

/// [`MERGED`], taken.
pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

/// The runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is.
fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    if masked_runs() {
        return crate::runs::changed(now, was);
    }
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        // Equal bytes, many at a time while they last (a page looked at
        // under a flight's writes hardly ever differs at all).
        while i + 512 <= n && now[i..i + 512] == was[i..i + 512] {
            i += 512;
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

/// Whether [`changed_runs`] and [`back_piece`]'s runs are found 64 bytes at
/// a time as one mask of the bytes that differ (`crate::runs`;
/// `VICTORY_CHANGED_RUNS=1`, off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs). The same runs either way (the test in
/// `crate::runs`); off, each differing run is walked byte by byte.
/// RipcuBAN/victory-fork `VICTORY_CHANGED_RUNS`: 3.8 ms less work a frame
/// on the submitting thread at equal draws.
fn masked_runs() -> bool {
    crate::asked!("VICTORY_CHANGED_RUNS")
}

/// The kernel's page.
const KERNEL_PAGE: usize = 4096;

/// Whether a refresh looks if what counts as written is only what a landing
/// put there, and then sends nothing of it up (`VICTORY_LAND_ECHO=0`: it copies
/// and sends it, as before).
///
/// What shaders wrote comes down, goes into title memory and into the CPU's
/// side of the copy alike. In memory the kernel watches that is a write like
/// any other (it cannot be told as the guards' blocks can, `crate::land`), and
/// the next refresh of it copied the pages and sent them up again: in the dorm
/// 14.4 MB a frame of one copy of 90 MB whose 263 pieces were all fetched and
/// all sent, 28 of 72 MB over the bus in all (run submit-2). Only pages a
/// landing was noted in are compared, 4 KiB at a time: a page that is not the
/// same goes up whole, as before, and so does every other.
fn land_echo() -> bool {
    crate::toggled!("VICTORY_LAND_ECHO")
}

/// Whether every page a copy in the card's memory held before and that is
/// written since is looked at 4 KiB at a time as [`land_echo`] looks at the
/// pages a landing wrote, and only the 4 KiB that changed go up
/// (`VICTORY_TAKE_BLOCKS=1`; off by default: the page goes up whole, as
/// before; with `VICTORY_AB` naming it, on and off while the title runs).
/// Only where [`Shadow::take`] copies without the card's merge
/// (`crate::host::merge`) and without `crate::host::upcheck`, as the landing
/// echo there does.
///
/// Why: standing, the pages of such copies that the title wrote were 26 MB
/// a frame there and the dwords it changed in them 3 MB; sent whole they
/// were 27 MB a frame over the bus. Sending only the dwords
/// ([`send_changed`]) saved the card as much but made 280,000 ranges a
/// frame, 5 ms more of the submitting thread; blocks of 4 KiB are few
/// ranges. Measured there by turns of 4 s standing (106 phases, RTX 4060 Ti):
/// 10 MB sent a frame against 27 to 28, the frame's median -1.69 ms, the
/// submitting thread -1.87 ms (it writes the 4 KiB that changed, not the
/// page).
///
/// From NotRexed (`TAKE_BLOCKS`,
/// on there).
fn take_blocks() -> bool {
    crate::asked!("VICTORY_TAKE_BLOCKS")
}

/// Since the last frame-rate line: bytes found to be a landing's alone, and
/// bytes a landing was noted in that were the title's too.
pub(crate) static ECHO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether a refresh of a copy in the card's memory takes, and sends up,
/// the dwords that title memory changed and no others
/// (`VICTORY_SEND_CHANGED=1`; off: the 64 KiB pages written since it last
/// took them, whole). Off since run tile1-0: the room lost its indirect light
/// and geometry exploded; run bis1-0, the same but for this, was right.
///
/// A page that counts as written is mostly not the title's doing, or not all
/// of it: a word the title wrote, and around it what shaders wrote and the
/// title never touched; or only what the relay put into title memory, which
/// the card and the CPU's side hold already ([`Shadow::card_merge_relay`]).
/// Sent up whole, such a page goes over whatever the card holds there that
/// did not come back yet, or never will (a write through a view nobody
/// declared): what stood on the card, newer, was gone.
///
/// What it rests on: the CPU's side is what the card's side was last known
/// to hold, for every range no shader may be writing (no refresh touches
/// the others). So a dword goes up only if title memory holds another value
/// of it than the CPU's side, which then holds it too; title memory is read
/// once, what is compared is what is stored and sent. Dwords, not bytes:
/// no shader writes less, and the title's bytes beside a changed one in its
/// dword are those the CPU's side holds.
///
/// A page never taken goes up whole as long as no shader's write was ever
/// declared for the copy. After that it is compared as any other: the CPU's
/// side and the card's began as zeros, both.
///
/// What it cannot know: that the title wrote a value over the same value.
/// Where a shader wrote in between, through a view nobody declared, the
/// shader's stays.
fn send_changed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::copystat::mode() != 0 {
            return false;
        }
        std::env::var_os("VICTORY_SEND_CHANGED").is_some_and(|v| v != "0")
    })
}

/// Since the last frame-rate line, of pages taken into copies in the
/// card's memory ([`send_changed`]): bytes compared, those of pages that
/// held the same, bytes to go up, and the runs they are.
static SEND: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`SEND`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn send_stats() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| SEND[i].swap(0, Ordering::Relaxed))
}

/// Whether what shaders wrote goes into title memory run by run
/// ([`put_changed`]; on by default, `VICTORY_EXACT_BACK=0` writes the whole
/// stretch from the first changed byte to the last, as before).
pub(crate) fn exact_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_EXACT_BACK").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line: pieces put back by [`put_changed`], the
/// writes they took, the bytes written, and the pieces whose runs were
/// joined over bytes that had not changed.
pub(crate) static PUT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The dwords (of title memory from `at` on) where `merged` differs from
/// `title`, as (offset, bytes) in order, joined where at most `gap` bytes
/// lie between.
fn dword_runs(at: usize, title: &[u8], merged: &[u8], gap: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (from, n) in changed_runs(merged, title) {
        // Shaders write dwords: the whole of each.
        let lo = ((at + from) & !3).max(at) - at;
        let hi = ((at + from + n + 3) & !3).min(at + title.len()) - at;
        match runs.last_mut() {
            Some((a, len)) if lo <= *a + *len + gap => *len = (*len).max(hi - *a),
            _ => runs.push((lo, hi - lo)),
        }
    }
    runs
}

/// [`dword_runs`] with no gap, the fast way where it can be: a frame compares
/// 12 MB this way and finds 80,000 runs.
fn word_runs(at: usize, title: &[u8], held: &[u8]) -> Vec<(usize, usize)> {
    #[cfg(target_arch = "x86_64")]
    if at.is_multiple_of(4) && title.len().is_multiple_of(4) && title.len() == held.len() && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2, and the lengths are the same.
        return unsafe { word_runs_avx2(title, held) };
    }
    dword_runs(at, title, held, 0)
}

/// # Safety
/// AVX2, and two slices of one length, whole words.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn word_runs_avx2(title: &[u8], held: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::*;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut push = |from: usize, len: usize| match runs.last_mut() {
        Some((a, n)) if *a + *n == from => *n += len,
        _ => runs.push((from, len)),
    };
    let n = title.len();
    let mut i = 0;
    while i + 256 <= n {
        let mut differ = 0u64;
        for k in 0..8 {
            // SAFETY: inside both slices (`i + 256 <= n`).
            let same = unsafe {
                _mm256_cmpeq_epi32(
                    _mm256_loadu_si256(title.as_ptr().add(i + 32 * k).cast()),
                    _mm256_loadu_si256(held.as_ptr().add(i + 32 * k).cast()),
                )
            };
            differ |= u64::from(!_mm256_movemask_ps(_mm256_castsi256_ps(same)) as u8) << (8 * k);
        }
        while differ != 0 {
            let first = differ.trailing_zeros();
            let count = (differ >> first).trailing_ones();
            push(i + 4 * first as usize, 4 * count as usize);
            if first + count >= 64 {
                break;
            }
            differ &= u64::MAX << (first + count);
        }
        i += 256;
    }
    while i + 4 <= n {
        if title[i..i + 4] != held[i..i + 4] {
            push(i, 4);
        }
        i += 4;
    }
    runs
}

/// Whether [`Shadow::take`] compares title memory with the CPU's side and
/// writes what differs in one pass, 32 bytes at a time
/// ([`word_runs_and_update`]; `VICTORY_SHADOW_FUSED_UPDATE=1`, off by
/// default; with `VICTORY_AB` naming it, on and off while the title runs).
/// Off: [`dword_runs`] finds the runs byte by byte and each is copied after
/// it. The same runs and the same bytes either way (the test in
/// `merge_tests`). trustno1-coder/VIctory-NVIDIA#1637 (Bazovsky): about
/// 80,000 runs and as many small copies a frame gone, part of 2.6 ms less on
/// the submitting thread with the PR's other two changes.
fn shadow_fused_update() -> bool {
    crate::asked!("VICTORY_SHADOW_FUSED_UPDATE")
}

/// [`dword_runs`] (no gap) of `held` against `title`, with each run written
/// from `title` into `held` as it is found: one pass over both, no copy a
/// run. `before` is called once, before the first byte is written, if
/// anything is (so that what has to go before a write, goes before it).
/// The runs are those of `dword_runs(at, held, title, 0)` and `held` ends
/// as `title`'s bytes in them, whichever way it is done.
fn word_runs_and_update(at: usize, held: &mut [u8], title: &[u8], before: impl FnMut()) -> Vec<(usize, usize)> {
    let mut before = before;
    #[cfg(target_arch = "x86_64")]
    if at.is_multiple_of(4) && title.len().is_multiple_of(4) && title.len() == held.len() && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2, and the lengths are the same.
        return unsafe { word_runs_and_update_avx2(held, title, &mut before) };
    }
    let runs = dword_runs(at, held, title, 0);
    if !runs.is_empty() {
        before();
    }
    for &(a, len) in &runs {
        held[a..a + len].copy_from_slice(&title[a..a + len]);
    }
    runs
}

/// # Safety
/// AVX2, and two slices of one length, whole words.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn word_runs_and_update_avx2(held: &mut [u8], title: &[u8], before: &mut impl FnMut()) -> Vec<(usize, usize)> {
    use std::arch::x86_64::*;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut push = |from: usize, len: usize| match runs.last_mut() {
        Some((a, n)) if *a + *n == from => *n += len,
        _ => runs.push((from, len)),
    };
    let mut first_write = true;
    let n = title.len();
    let mut i = 0;
    while i + 256 <= n {
        let mut differ = 0u64;
        for k in 0..8 {
            // SAFETY: inside both slices (`i + 256 <= n`).
            let (tv, hv) = unsafe {
                (_mm256_loadu_si256(title.as_ptr().add(i + 32 * k).cast()), _mm256_loadu_si256(held.as_ptr().add(i + 32 * k).cast()))
            };
            let m = !_mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(tv, hv))) as u8;
            if m != 0 {
                if first_write {
                    first_write = false;
                    before();
                }
                // The dwords that are the same in both are stored as they
                // are: all 32 bytes go, in one store.
                // SAFETY: as above; `held` is the caller's alone.
                unsafe { _mm256_storeu_si256(held.as_mut_ptr().add(i + 32 * k).cast(), tv) };
            }
            differ |= u64::from(m) << (8 * k);
        }
        while differ != 0 {
            let first = differ.trailing_zeros();
            let count = (differ >> first).trailing_ones();
            push(i + 4 * first as usize, 4 * count as usize);
            if first + count >= 64 {
                break;
            }
            differ &= u64::MAX << (first + count);
        }
        i += 256;
    }
    while i + 4 <= n {
        if title[i..i + 4] != held[i..i + 4] {
            if first_write {
                first_write = false;
                before();
            }
            held[i..i + 4].copy_from_slice(&title[i..i + 4]);
            push(i, 4);
        }
        i += 4;
    }
    runs
}

/// Whether the pages of [`Shadow::merge_under_writes`] are compared on several
/// threads (`VICTORY_UNDER_WIDE=0`: on the submitting one).
fn under_wide() -> bool {
    crate::toggled!("VICTORY_UNDER_WIDE")
}

/// What shaders wrote goes into title memory from `at` on: `title` is what
/// was read there, `merged` the same with their bytes put in. Only the
/// dwords that differ are written. The whole stretch from the first changed
/// byte to the last was: between the read and the write the title's own
/// threads, or data streamed in, may have written the bytes between (a heap
/// holds what shaders write beside what the CPU does), and those writes were
/// undone. Beside running title threads (the relay) that is a piece of
/// memory going back in time now and then: runs pool1, blame1 and seriess2
/// ended in the title decoding garbage.
///
/// shortcut: a piece with very many runs has them joined over small gaps,
/// where the old race is left.
fn put_changed(at: usize, title: &[u8], merged: &[u8]) -> usize {
    // (`VICTORY_ASK_SHARED`: a floor where it lies once the bytes are in.)
    let _floor = crate::watch::we_write(at, title.len());
    crate::watch::landing(at, title.len());
    if !exact_back() {
        crate::host::write_mapped(at as *mut u8, merged.as_ptr(), merged.len());
        return merged.len();
    }
    if crate::safecopy::on() {
        PUT[0].fetch_add(1, Ordering::Relaxed);
        PUT[2].fetch_add(merged.len() as u64, Ordering::Relaxed);
        let since = crate::watch::changes();
        // SAFETY: title memory; a page of it that is not there fails the
        // put, and the rest is put page by page.
        if unsafe { crate::safecopy::put_changed(at as *mut u8, title, merged) } {
            return merged.len();
        }
        let mut from = 0;
        while from < merged.len() {
            let n = (4096 - (at + from) % 4096).min(merged.len() - from);
            let (was, now) = (&title[from..from + n], &merged[from..from + n]);
            // SAFETY: as above.
            let put = || unsafe { crate::safecopy::put_changed((at + from) as *mut u8, was, now) };
            // A page that is away only while the runtime changes a mapping
            // beside it gets its bytes when that is done.
            if !put() && !crate::watch::again_after_change(since, put) {
                crate::watch::lost("what shaders wrote", at + from, n);
            }
            from += n;
        }
        return merged.len();
    }
    let mut runs = dword_runs(at, title, merged, 0);
    if runs.len() > 64 {
        runs = dword_runs(at, title, merged, 32);
        PUT[3].fetch_add(1, Ordering::Relaxed);
    }
    let mut written = 0;
    for &(from, n) in &runs {
        crate::host::write_mapped((at + from) as *mut u8, merged[from..].as_ptr(), n);
        written += n;
    }
    PUT[0].fetch_add(1, Ordering::Relaxed);
    PUT[1].fetch_add(runs.len() as u64, Ordering::Relaxed);
    PUT[2].fetch_add(written as u64, Ordering::Relaxed);
    written
}

/// For `crate::land`'s measurement: a piece as [`Shadow::card_merge_relay`]
/// lands it without `VICTORY_LAND`: `n` bytes at `now`, `held` what the CPU's
/// side held, both the caller's alone.
#[cfg(test)]
pub(crate) fn land_as_before(start: usize, now: usize, held: usize, n: usize, title: &mut Vec<u8>) {
    // SAFETY: the caller's.
    let (gpu, held) = unsafe { (std::slice::from_raw_parts(now as *const u8, n), std::slice::from_raw_parts_mut(held as *mut u8, n)) };
    let Some(first) = first_difference(gpu, held) else {
        return;
    };
    let last = last_difference(gpu, held).unwrap_or(first);
    let n = last + 1 - first;
    title.clear();
    title.resize(n, 0);
    assert!(crate::host::read_into((start + first) as *const u8, title));
    let was = title.clone();
    if merge_piece(&gpu[first..=last], &mut held[first..=last], title) {
        put_changed(start + first, &was, title);
    }
}

#[cfg(test)]
mod merge_tests {
    use super::{PIECE, back_piece, changed_runs, dword_runs, put_changed, word_runs, word_runs_and_update};

    /// A piece put back takes the GPU's bytes where the copy changed and
    /// the title's everywhere else, reads and writes title memory only from
    /// the first change to the last, and its scratch holds that stretch and
    /// no more: not the 64 KiB per range it once was.
    #[test]
    fn a_piece_put_back_reads_only_its_stretch() {
        let old: Vec<u8> = (0..PIECE).map(|i| (i * 7 + i / 251) as u8).collect();
        // The title wrote 7 and 40,000 since the snapshot; the GPU wrote 5,
        // 9 and 40,000 (the GPU's byte wins where both wrote).
        let mut title_memory = old.clone();
        title_memory[7] ^= 0x11;
        title_memory[40_000] ^= 0x22;
        let mut host = old.clone();
        for at in [5, 9] {
            host[at] ^= 0x33;
        }
        let gpu = host.clone();
        let mut scratch = Vec::new();
        let (mut mask, mut runs) = (Vec::new(), Vec::new());
        let mut asked = None;
        let read = |first: usize, into: &mut [u8]| {
            asked = Some((first, into.len()));
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), Some((5, 5)));
        assert_eq!(asked, Some((5, 5)));
        let mut wanted = title_memory[5..10].to_vec();
        wanted[0] = gpu[5];
        wanted[4] = gpu[9];
        assert_eq!(scratch, wanted);
        assert_eq!(host[5..10], wanted);
        // Only the GPU's two bytes are written back (upstream #2009).
        assert_eq!(runs, [(0, 1), (4, 1)]);
        // The copy outside the stretch is left as it was.
        assert!(host[..5] == gpu[..5] && host[10..] == gpu[10..]);
        assert!(scratch.capacity() < PIECE / 2, "scratch of {} bytes for a stretch of 5", scratch.capacity());

        // Nothing differs: title memory is not read.
        let mut same = old.clone();
        assert_eq!(back_piece(&mut same, &old, &mut scratch, &mut mask, &mut runs, |_, _| unreachable!()), None);
        // Title memory not there: nothing to write, the copy unchanged.
        let mut host = gpu.clone();
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, |_, _| false), None);
        assert!(host == gpu);
        // The GPU wrote what the title holds already: nothing to write.
        let mut title_memory = old.clone();
        title_memory[5] = gpu[5];
        title_memory[9] = gpu[9];
        let mut host = gpu.clone();
        let read = |first: usize, into: &mut [u8]| {
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), None);
        // A whole piece changed: the scratch grows to it.
        let mut host: Vec<u8> = old.iter().map(|b| !b).collect();
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, |_, into| into.len() == PIECE), Some((0, PIECE)));
        assert_eq!(scratch.len(), PIECE);
    }

    /// A byte the shader and the title both changed while the GPU ran keeps
    /// the title's (the shader computed it from the copy's older data); a
    /// byte only the shader changed goes back, and only such bytes are in
    /// the runs to write (PalmVIDev e0b70476, upstream #2009).
    #[test]
    fn a_byte_both_changed_keeps_the_titles_and_only_gpu_bytes_are_written() {
        let old = vec![1u8, 2, 3, 4, 5, 6];
        let mut host = old.clone();
        host[1] = 20; // the GPU alone
        host[3] = 40; // both
        host[4] = 50; // the GPU alone
        let mut title_memory = old.clone();
        title_memory[3] = 44;
        title_memory[5] = 66; // the title alone
        let (mut scratch, mut mask, mut runs) = (Vec::new(), Vec::new(), Vec::new());
        let read = |first: usize, into: &mut [u8]| {
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), Some((1, 4)));
        assert_eq!(scratch, [20, 3, 44, 50], "the title's byte where both changed");
        assert_eq!(host[1..5], [20, 3, 44, 50], "the copy takes the result");
        assert_eq!(runs, [(0, 1), (3, 1)], "the GPU's bytes only");
    }


    /// What shaders wrote reaches a page that is away only while the runtime
    /// changes a mapping; a page that stays away loses it, and nothing else.
    #[test]
    fn a_put_waits_for_a_change_of_mapping() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: a reservation of ours, nothing of it committed.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(at, 0);
        put_changed(at, &[0; 64], &[3; 64]);
        let (began, wait) = std::sync::mpsc::channel();
        let change = std::thread::spawn(move || {
            let _changing = crate::watch::title_memory_remapping();
            began.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            // SAFETY: the reservation's first page.
            assert!(!unsafe { VirtualAlloc(at as _, 4096, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        });
        wait.recv().unwrap();
        put_changed(at, &[0; 64], &[1; 64]);
        change.join().unwrap();
        // SAFETY: committed by now.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, 64) }, [1; 64]);
        // SAFETY: our reservation.
        unsafe { VirtualFree(at as _, 0, MEM_RELEASE) };
    }

    /// Whole dwords around every changed byte and no other, whatever the
    /// alignment; small gaps joined only when asked.
    #[test]
    fn dword_runs_hold_the_dwords_that_changed() {
        let title: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
        for at in [0x1000usize, 0x1001, 0x1002, 0x1003] {
            for changes in [vec![0], vec![199], vec![5, 6], vec![8, 12, 40, 41, 43, 120]] {
                let mut merged = title.clone();
                for &c in &changes {
                    merged[c] ^= 0x55;
                }
                let runs = dword_runs(at, &title, &merged, 0);
                let held: Vec<usize> = runs.iter().flat_map(|&(a, n)| a..a + n).collect();
                let mut expect: Vec<usize> = (0..200).filter(|i| changes.iter().any(|c| (at + c) / 4 == (at + i) / 4)).collect();
                expect.dedup();
                assert_eq!(held, expect, "{at:#x} {changes:?}");
                let joined = dword_runs(at, &title, &merged, 32);
                assert!(joined.len() <= runs.len());
                assert!(runs.iter().all(|r| joined.iter().any(|j| j.0 <= r.0 && r.0 + r.1 <= j.0 + j.1)));
            }
        }
        assert!(dword_runs(0, &title, &title, 0).is_empty());
    }

    /// The runs hold exactly the bytes that differ: putting them into the
    /// old bytes gives the new ones, and no run holds an equal byte.
    /// What looking at a page that did not change costs, against the look
    /// eight bytes at a time that it was (a frame has some 250 of them, on
    /// the submitting thread). Run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn runs_of_equal_pages() {
        let (a, b) = (vec![7u8; 64 << 10], vec![7u8; 64 << 10]);
        let eights = || {
            let (now, was) = (std::hint::black_box(&a), std::hint::black_box(&b));
            let mut i = 0;
            while i + 8 <= now.len() && now[i..i + 8] == was[i..i + 8] {
                i += 8;
            }
            std::hint::black_box(i);
        };
        let best = |f: &dyn Fn()| {
            (0..500)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e6
                })
                .fold(f64::MAX, f64::min)
        };
        let runs = || drop(std::hint::black_box(changed_runs(std::hint::black_box(&a), std::hint::black_box(&b))));
        println!("64 KiB that are the same: {:.1} us by eights, {:.1} us now", best(&eights), best(&runs));
    }

    #[test]
    fn word_runs_are_the_dword_runs() {
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        for round in 0..200 {
            let n = 4 * (random() as usize % 400);
            let was: Vec<u8> = (0..n).map(|_| random() as u8).collect();
            let mut now = was.clone();
            for _ in 0..random() % 200 {
                if n == 0 {
                    break;
                }
                let at = random() as usize % n;
                let len = (random() as usize % 24).min(n - at);
                for b in &mut now[at..at + len] {
                    *b = random() as u8;
                }
            }
            assert_eq!(word_runs(0x1000, &now, &was), dword_runs(0x1000, &now, &was, 0), "round {round}");
        }
    }

    /// One pass that compares and writes finds the runs of `dword_runs` and
    /// leaves the bytes of copying each, with `before` called once before
    /// any write and not at all when nothing differs: by 256 bytes and in
    /// the tail after them, at a start that is not whole words, and over
    /// lengths that are not.
    #[test]
    fn word_runs_and_update_are_dword_runs_and_their_copies() {
        let mut seed = 19u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let check = |at: usize, held: &[u8], title: &[u8], what: &str| {
            let runs = dword_runs(at, held, title, 0);
            let mut copied = held.to_vec();
            for &(a, len) in &runs {
                copied[a..a + len].copy_from_slice(&title[a..a + len]);
            }
            let mut got = held.to_vec();
            let mut calls = 0;
            let got_runs = word_runs_and_update(at, &mut got, title, || calls += 1);
            assert_eq!(got_runs, runs, "runs ({what})");
            assert_eq!(got, copied, "bytes ({what})");
            assert_eq!(got, title, "all of it ({what})");
            assert_eq!(calls, usize::from(!runs.is_empty()), "before ({what})");
        };
        for round in 0..300 {
            let n = 4 * (random() as usize % 1100);
            let held: Vec<u8> = (0..n).map(|_| random() as u8).collect();
            let mut title = held.clone();
            for _ in 0..random() % 200 {
                if n == 0 {
                    break;
                }
                let at = random() as usize % n;
                let len = (random() as usize % 40).min(n - at);
                for b in &mut title[at..at + len] {
                    *b = random() as u8;
                }
            }
            check(0x1000, &held, &title, &format!("round {round}"));
            // Only the tail after the last 256 bytes differs.
            let mut tail = held.clone();
            if !n.is_multiple_of(256) {
                tail[n - 1] ^= 0x80;
            }
            check(0x1000, &held, &tail, &format!("tail of round {round}"));
        }
        // The other way: a start or a length that is not whole words.
        for &(at, n) in &[(0x1001, 0), (0x1001, 1), (0x1001, 19), (0x1003, 275), (0x1000, 37), (0x1002, 1030)] {
            let held: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            let title: Vec<u8> = held.iter().enumerate().map(|(i, &b)| if i % 3 == 0 { b ^ 0x5a } else { b }).collect();
            check(at, &held, &title, &format!("at {at:#x}, {n} bytes"));
        }
        // All 64 words of a block differ (the loop's last run), and none.
        for n in [0usize, 4, 252, 256, 512, 772, 4096] {
            let held: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let all: Vec<u8> = held.iter().map(|&b| b ^ 0xff).collect();
            check(0x1000, &held, &all, &format!("all of {n}"));
            check(0x1000, &held, &held, &format!("none of {n}"));
        }
    }

    #[test]
    fn changed_runs_are_exactly_the_bytes_that_differ() {
        let was: Vec<u8> = (0..300u32).map(|i| (i * 13 + 5) as u8).collect();
        for changes in [vec![], vec![0], vec![299], vec![7, 8, 9], vec![7, 9], vec![15, 16, 17, 23, 24, 64, 65, 66, 67, 68, 69, 70, 71, 72, 298, 299]] {
            let mut now = was.clone();
            for &at in &changes {
                now[at] ^= 0x41;
            }
            let runs = changed_runs(&now, &was);
            let mut put = was.clone();
            let mut held = Vec::new();
            for &(at, n) in &runs {
                assert!(n > 0);
                put[at..at + n].copy_from_slice(&now[at..at + n]);
                held.extend(at..at + n);
            }
            assert_eq!(put, now, "{changes:?}");
            assert_eq!(held, changes, "{changes:?}");
            // Runs do not touch: two that did would be one.
            assert!(runs.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0), "{changes:?}");
        }
        assert!(changed_runs(&[], &[]).is_empty());
    }
}

/// Host copies alive (also those only a list, a descriptor pass or a
/// snapshot still holds) and the bytes of title memory they copy.
static LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Of those, the ones of under 64 KiB, each a committed buffer of 64 KiB
/// at least, and the bytes of title memory they copy (list review N8: what
/// packing small copies into shared buffers could save, counted first).
static SMALL: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A committed buffer's least size.
const COMMITTED: u64 = 64 << 10;

/// [`SMALL`]: count, bytes copied.
#[cfg(feature = "diagnostics")]
pub(crate) fn small_copies() -> [u64; 2] {
    SMALL.each_ref().map(|c| c.load(Ordering::Relaxed))
}

fn count_small(len: u64, up: bool) {
    if len < COMMITTED {
        if up {
            SMALL[0].fetch_add(1, Ordering::Relaxed);
            SMALL[1].fetch_add(len, Ordering::Relaxed);
        } else {
            SMALL[0].fetch_sub(1, Ordering::Relaxed);
            SMALL[1].fetch_sub(len, Ordering::Relaxed);
        }
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        if self.place.is_some() {
            // Never counted with the copies (`Shadow::placed`).
            crate::inplace::gone(self.window, self.len);
            return;
        }
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        count_small(self.len, false);
        if self.kept.get_mut().unwrap_or_else(|e| e.into_inner()).1 {
            KEPT_BYTES.fetch_sub(self.len, Ordering::Relaxed);
        }
        let window = self.window;
        if self.mapped {
            WINDOW_MAPPED_BYTES.fetch_sub(self.len, Ordering::Relaxed);
        }
        let rebar = !self.bar.is_null();
        if let Some(card) = &mut self.card {
            if rebar {
                rebar::BYTES.fetch_sub(card.size, Ordering::Relaxed);
            } else if window {
                WINDOW_CARD_BYTES.fetch_sub(card.size, Ordering::Relaxed);
            } else {
                CARD_BYTES[0].fetch_sub(card.size, Ordering::Relaxed);
            }
            if card.before.get_mut().unwrap_or_else(|e| e.into_inner()).is_some() {
                CARD_BYTES[1].fetch_sub(card_hash_bytes(card.size), Ordering::Relaxed);
            }
            if let Some(base) = card.counted {
                let which = match (*card.thin.get_mut(), *card.declared.get_mut()) {
                    (true, _) => 2,
                    (false, true) => 1,
                    (false, false) => 0,
                };
                CARD_SIDES[base + which].fetch_sub(card.size, Ordering::Relaxed);
            }
        }
    }
}

/// Whether a copy's snapshot is kept from one submission to the next and
/// only the pieces that changed in between are taken again
/// (`VICTORY_KEEP_SNAPSHOTS=1`; off by default).
///
/// A snapshot is the copy's bytes before a submission, to find what its
/// shaders wrote. Taken anew for every submission it is 1,050 MB of copying
/// a frame (72-86 ms in gameplay, runs 61 and 62) for buffers of which
/// 100 MB changed. Kept, a piece of it is taken again only after something
/// changed the copy there: a refresh from title memory ([`Shadow::copy`]),
/// shader writes found after a submission, or the bytes put back then
/// ([`Shadow::copy_back`]).
///
/// What it assumes, and why it is not on by default: that nothing else
/// writes a copy. A shader that writes a buffer through a view we did not
/// declare as written (we declare the unordered-access views of shaders
/// that can store) changes the copy unseen; with a fresh snapshot that
/// write is simply never put back, with a kept one it would be taken for a
/// write of a later submission and put back then, over whatever the title
/// wrote there since.
fn keeps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_SNAPSHOTS").is_some_and(|v| v == "1"))
}

/// Bytes of the snapshots kept, and the most that may be.
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);
/// `VICTORY_KEEP_SNAPSHOTS_MB`, 256 unless set (it was 768: run 80, with
/// kept snapshots beside copies in the card's memory, ran the PC out of
/// memory in 27 s; kept snapshots are the PC's memory, all of it resident).
fn kept_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_KEEP_SNAPSHOTS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256) << 20
    })
}

/// The 64 KiB pieces, cut at multiples of 64 KiB of title memory, that
/// hold offsets `[from, to)` of a copy of memory from `start` on
/// (`from < to`); piece 0 holds offset 0.
fn pieces_of(start: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let first = start / PIECE;
    (start + from) / PIECE - first..(start + to - 1) / PIECE - first + 1
}

/// The offsets that piece `piece` holds of a copy of `len` bytes of memory
/// from `start` on.
fn piece_at(start: usize, len: usize, piece: usize) -> (usize, usize) {
    let first = start / PIECE;
    let lo = ((first + piece) * PIECE).saturating_sub(start);
    let hi = ((first + piece + 1) * PIECE - start).min(len);
    (lo, hi)
}

#[cfg(test)]
mod piece_tests {
    use super::{PIECE, piece_at, pieces_of};

    /// The pieces cover a copy without gaps, each cut where the compare
    /// cuts (at multiples of 64 KiB of title memory).
    #[test]
    fn pieces_cover_the_copy_as_the_compare_cuts_it() {
        for start in [0usize, 1, 4096, PIECE - 1, PIECE, PIECE + 77, 5 * PIECE + 12345] {
            for len in [1usize, 100, PIECE - 1, PIECE, PIECE + 1, 3 * PIECE + 500] {
                let count = pieces_of(start, 0, len).end;
                let mut at = 0;
                for piece in 0..count {
                    let (lo, hi) = piece_at(start, len, piece);
                    assert_eq!(lo, at, "{start} {len} {piece}");
                    // As `Shadow::differing` cuts: to the next multiple.
                    let n = (PIECE - (start + at) % PIECE).min(len - at);
                    assert_eq!(hi, at + n, "{start} {len} {piece}");
                    assert_eq!(pieces_of(start, lo, hi), piece..piece + 1);
                    assert_eq!(pieces_of(start, hi - 1, hi), piece..piece + 1);
                    at = hi;
                }
                assert_eq!(at, len, "{start} {len}");
                assert_eq!(pieces_of(start, 0, len), 0..count);
            }
        }
    }
}

/// The pages of `[a, e)` (title addresses, `a < e`) that a copy whose
/// first page is `base` must take from title memory before it holds the
/// title's bytes: those it never took (`copied` 0), whether or not the
/// title wrote them since tracking began, and those `written` (as
/// `crate::watch::writes` gives it, by page in order) shows written after
/// the copy took them. As [`Shadow::copy_stale`] decides it.
///
/// [`Shadow::stale_under_writes`] and [`Shadow::merge_under_writes`] looked
/// at `written` alone, so a page of a range shaders may be writing that the
/// copy never took, and the title had not written lately, was neither
/// merged nor a reason to settle; the refresh leaves such ranges alone, and
/// shaders read zeros there (fxceless/victory-fork#206: missing geometry
/// with `VICTORY_LATE_WAIT`/`VICTORY_RELAY`).
fn stale_pages_in(base: usize, copied: &[u64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    if stale_linear() {
        return stale_pages_linear(base, copied, a, e, written);
    }
    stale_pages_searched(base, copied, a, e, written)
}

/// Whether [`stale_pages_in`] walks `written` once beside the pages
/// ([`stale_pages_linear`]; `VICTORY_STALE_LINEAR=1`, off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs). Off: a binary
/// search of `written` for each page of the range ([`stale_pages_searched`]).
/// The same pages either way (the tests in `stale_tests`).
/// trustno1-coder/VIctory-NVIDIA#1637 (Bazovsky), part of 2.6 ms less a
/// frame on the submitting thread with the PR's other two changes.
fn stale_linear() -> bool {
    crate::asked!("VICTORY_STALE_LINEAR")
}

/// [`stale_pages_in`], one binary search of `written` a page.
fn stale_pages_searched(base: usize, copied: &[u64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    (a / PAGE..e.div_ceil(PAGE))
        .filter(|&page| page >= base)
        .filter(|&page| match copied.get(page - base) {
            None => false,
            Some(0) => true,
            Some(&at) => written
                .binary_search_by_key(&page, |&(p, _)| p)
                .is_ok_and(|i| written[i].1 > at),
        })
        .collect()
}

/// [`stale_pages_in`], with `written` (by page in order, each once) walked
/// once beside the pages of the range, from the first at or after its own.
fn stale_pages_linear(base: usize, copied: &[u64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    let lo = (a / PAGE).max(base);
    let hi = e.div_ceil(PAGE).min(base + copied.len());
    if lo >= hi {
        return Vec::new();
    }
    let mut wi = written.partition_point(|&(p, _)| p < lo);
    let mut out = Vec::new();
    for page in lo..hi {
        let at = copied[page - base];
        if at == 0 {
            out.push(page);
            continue;
        }
        while wi < written.len() && written[wi].0 < page {
            wi += 1;
        }
        if wi < written.len() && written[wi].0 == page && written[wi].1 > at {
            out.push(page);
        }
    }
    out
}

/// `runs` (from, to, whether the copy held it before), cut in those of pages
/// held before (`pages`: page number and asking, in order) to the parts of
/// each page that were written since (`parts`: a bit for each 4 KiB).
fn by_parts(runs: Vec<(usize, usize, bool)>, pages: &[(usize, u64)], parts: &[u16]) -> Vec<(usize, usize, bool)> {
    by_parts_as(runs, pages, parts, take_lean())
}

/// [`by_parts`]; `lean` ([`take_lean`]): a page's written parts gone through
/// a run of them at a time ([`part_runs`]), not part by part. The runs are
/// the same either way: parts next to each other were joined as they came.
fn by_parts_as(runs: Vec<(usize, usize, bool)>, pages: &[(usize, u64)], parts: &[u16], lean: bool) -> Vec<(usize, usize, bool)> {
    const PART: usize = PAGE / 16;
    if parts.iter().all(|&p| p == u16::MAX) {
        return runs;
    }
    // Parts `[k, past)` of `page`, cut to `[from, to)`, joined to the run
    // before where they meet it.
    let put = |out: &mut Vec<(usize, usize, bool)>, page: usize, (k, past): (usize, usize), (from, to): (usize, usize)| {
        let (a, b) = ((page * PAGE + k * PART).max(from), (page * PAGE + past * PART).min(to));
        if a >= b {
            return;
        }
        match out.last_mut() {
            Some((_, end, true)) if *end == a => *end = b,
            _ => out.push((a, b, true)),
        }
    };
    let mut out: Vec<(usize, usize, bool)> = Vec::with_capacity(runs.len() + pages.len());
    let mut pages = pages.iter().zip(parts).peekable();
    for (from, to, known) in runs {
        if !known {
            out.push((from, to, known));
            continue;
        }
        while let Some((&(page, _), &parts)) = pages.next_if(|((page, _), _)| page * PAGE < to) {
            if lean {
                for run in part_runs(parts) {
                    put(&mut out, page, run, (from, to));
                }
            } else {
                for k in (0..16).filter(|k| parts >> k & 1 != 0) {
                    put(&mut out, page, (k, k + 1), (from, to));
                }
            }
        }
    }
    out
}

/// The runs of written 4 KiB parts of a 64 KiB page (`parts`, a bit each),
/// in address order: first part and past the last. From
/// trustno1-coder/VIctory-NVIDIA 9780f5c4 (Brazzo978, `part_runs`).
fn part_runs(parts: u16) -> impl Iterator<Item = (usize, usize)> {
    // (Widened, so that a run that ends at the last part clears as any.)
    let mut left = u32::from(parts);
    std::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        let first = left.trailing_zeros();
        let end = first + (left >> first).trailing_ones();
        left &= u32::MAX << end;
        Some((first as usize, end as usize))
    })
}

/// Whether a refresh's work on a copy is done with fewer locks and shared
/// counters (`VICTORY_TAKE_LEAN=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs; read once a call):
/// - [`Shadow::take`] and [`Shadow::take_landed`] note the runs they changed
///   for the card ([`Shadow::card_changed_runs`]: the card side's dirty list,
///   under its lock) and add to the counters of what is sent ([`SEND`],
///   [`ECHO`]: atomics every helper writes) once a call, not once for each
///   64 KiB (or 4 KiB) page;
/// - a refresh that took no page again asks no parts of the journal
///   ([`crate::watch::parts_written`], its lock) for none, and [`by_parts`]
///   goes through a page's written parts a run at a time;
/// - [`Shadow::update_free`] writes the copy's watch state only when it
///   changes (a store of the same value made every helper's cache line of
///   the copy stale).
///
/// The same bytes copied, the same runs noted, in the same order: only when
/// within a call. From trustno1-coder/VIctory-NVIDIA f37bf099 (qlfu, "avoid
/// redundant locks ... in refresh hot path") and 9780f5c4 (Brazzo978,
/// "coalesce written page parts into copy runs"), 29 Nov, GPL-3.0; part 3's
/// #23; unmeasured there. Written for this tree, whose `take` differs (the
/// fused arena, the card's memory mapped by the CPU).
fn take_lean() -> bool {
    crate::asked!("VICTORY_TAKE_LEAN")
}

#[cfg(test)]
mod landing_tests {
    use super::{KERNEL_PAGE, Shadow};

    /// A page that only a landing wrote is not sent up again; one the title
    /// wrote too is, and so is every page no landing was noted in.
    #[test]
    fn what_a_landing_wrote_is_not_sent_up_again() {
        const PAGES: usize = 6;
        let room = vec![7u8; (PAGES + 1) * KERNEL_PAGE];
        let title = room.as_ptr() as usize;
        let title = title.next_multiple_of(KERNEL_PAGE);
        let mut side = vec![7u8; PAGES * KERNEL_PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        let write = |page: usize| {
            // SAFETY: in `room`.
            unsafe { ((title + page * KERNEL_PAGE + 9) as *mut u8).write_volatile(8) }
        };
        let page = |from: usize, to: usize| (title + from * KERNEL_PAGE, title + to * KERNEL_PAGE);
        copy.note_landing(KERNEL_PAGE, 4 * KERNEL_PAGE);
        // Page 2: the title's too.
        write(2);
        let (from, to) = page(0, 6);
        copy.take_landed(from, to, false);
        let mut dirty = copy.take_dirty();
        dirty.sort_unstable();
        let part = |a: usize, b: usize| (a * KERNEL_PAGE, b * KERNEL_PAGE);
        assert_eq!(super::joined(dirty), [part(0, 1), part(2, 3), part(4, 6)]);
        assert_eq!(side[2 * KERNEL_PAGE + 9], 8);
        // Looked at: from here on as any other.
        let (from, to) = page(1, 2);
        copy.take_landed(from, to, false);
        assert_eq!(copy.take_dirty(), [part(1, 2)]);
        // In part: looked at again when the rest is.
        copy.note_landing(3 * KERNEL_PAGE, 3 * KERNEL_PAGE + 1);
        let (from, to) = page(3, 4);
        copy.take_landed(from, from + 100, false);
        copy.take_landed(from, to, false);
        assert_eq!(copy.take_dirty(), []);
        drop(room);
    }

    /// With every page looked at ([`super::take_blocks`]), only the 4 KiB the
    /// title changed go up, landing or not.
    #[test]
    fn only_the_blocks_the_title_changed_go_up() {
        const PAGES: usize = 6;
        let room = vec![7u8; (PAGES + 1) * KERNEL_PAGE];
        let title = (room.as_ptr() as usize).next_multiple_of(KERNEL_PAGE);
        let mut side = vec![7u8; PAGES * KERNEL_PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        // SAFETY (both): in `room`.
        unsafe {
            ((title + KERNEL_PAGE + 100) as *mut u8).write_volatile(9);
            ((title + 4 * KERNEL_PAGE + 4095) as *mut u8).write_volatile(9);
        }
        copy.take_landed(title, title + PAGES * KERNEL_PAGE, true);
        let mut dirty = copy.take_dirty();
        dirty.sort_unstable();
        let part = |a: usize, b: usize| (a * KERNEL_PAGE, b * KERNEL_PAGE);
        assert_eq!(super::joined(dirty), [part(1, 2), part(4, 5)]);
        assert_eq!((side[KERNEL_PAGE + 100], side[4 * KERNEL_PAGE + 4095]), (9, 9));
        // Nothing changed since: nothing goes up.
        copy.take_landed(title, title + PAGES * KERNEL_PAGE, true);
        assert_eq!(copy.take_dirty(), []);
        drop(room);
    }
}

#[cfg(test)]
mod parts_tests {
    use super::{PAGE, by_parts};

    #[test]
    fn runs_are_cut_to_the_parts_written() {
        const P: usize = PAGE / 16;
        let at = |page: usize, part: usize| page * PAGE + part * P;
        // Pages 10 and 11 again (from the middle of 10's part 1 on), 12
        // never taken, 14 again.
        let runs = vec![
            (at(10, 1) + 100, at(12, 0), true),
            (at(12, 0), at(13, 0), false),
            (at(14, 0), at(14, 9) + 7, true),
        ];
        let pages = [(10, 5), (11, 5), (14, 6)];
        assert_eq!(by_parts(runs.clone(), &pages, &[u16::MAX; 3]), runs);
        assert_eq!(
            by_parts(runs, &pages, &[0b1000_0000_0000_0011, 0b11, 0b10_0000_0000]),
            [
                (at(10, 1) + 100, at(10, 2), true),
                (at(10, 15), at(11, 2), true),
                (at(12, 0), at(13, 0), false),
                (at(14, 9), at(14, 9) + 7, true),
            ]
        );
    }

    /// [`super::part_runs`] (`VICTORY_TAKE_LEAN`) gives every written part
    /// once, in runs as long as they go, in order.
    #[test]
    fn part_runs_cover_exactly_the_written_parts() {
        use super::part_runs;
        for mask in 0..=u16::MAX {
            let mut again = 0u16;
            let mut before: Option<usize> = None;
            for (first, end) in part_runs(mask) {
                assert!(first < end && end <= 16, "{mask:#b}");
                // Apart from the run before: runs as long as they go.
                assert!(before.is_none_or(|b| b < first), "{mask:#b}");
                for part in first..end {
                    again |= 1 << part;
                }
                before = Some(end);
            }
            assert_eq!(again, mask);
        }
    }

    /// [`super::by_parts`] gives the same runs with `VICTORY_TAKE_LEAN` as
    /// without, for every page's parts, whole runs and cut ones.
    #[test]
    fn by_parts_is_the_same_lean() {
        use super::by_parts_as;
        const P: usize = PAGE / 16;
        let at = |page: usize, part: usize| page * PAGE + part * P;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..4000 {
            let pages = [(10, 5), (11, 5), (14, 6), (15, 6)];
            let parts: Vec<u16> = (0..4).map(|_| next() as u16).collect();
            let cut = (next() % P as u64) as usize;
            let runs = vec![
                (at(10, (next() % 16) as usize) + cut, at(12, 0), true),
                (at(12, 0), at(13, 0), false),
                (at(14, 0), at(15, (next() % 16) as usize) + cut, true),
            ];
            assert_eq!(by_parts_as(runs.clone(), &pages, &parts, true), by_parts_as(runs, &pages, &parts, false), "{parts:?}");
        }
    }

    /// [`super::part_ranges`]: runs of written parts as ranges, cut to the
    /// range merged.
    #[test]
    fn written_parts_are_ranges_cut_to_the_merge() {
        use super::part_ranges;
        const P: usize = PAGE / 16;
        let at = |part: usize| 3 * PAGE + part * P;
        assert_eq!(part_ranges(3, u16::MAX, at(0), at(16)), [(at(0), at(16))]);
        assert_eq!(part_ranges(3, 0, at(0), at(16)), []);
        assert_eq!(part_ranges(3, 0b1000_0000_0110_0001, at(0), at(16)), [(at(0), at(1)), (at(5), at(7)), (at(15), at(16))]);
        // From the middle of part 5 to that of part 15.
        assert_eq!(part_ranges(3, 0b1000_0000_0110_0001, at(5) + 9, at(15) + 4), [(at(5) + 9, at(7)), (at(15), at(15) + 4)]);
        assert_eq!(part_ranges(3, 0b1, at(1), at(16)), []);
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;

    #[test]
    fn pages_never_taken_are_stale_written_or_not() {
        let base = 0x100;
        let copied = [5, 0, 5, 5];
        let at = |page: usize| page * PAGE;
        // Page 0x101 was never taken; page 0x102 was written after it was
        // taken, page 0x103 before.
        let written = [(0x102, 6), (0x103, 4)];
        assert_eq!(stale_pages_in(base, &copied, at(0x100), at(0x104), &written), [0x101, 0x102]);
        // Part of a page counts as the page; pages outside the copy do not.
        assert_eq!(stale_pages_in(base, &copied, at(0x101) + 8, at(0x101) + 16, &[]), [0x101]);
        assert!(stale_pages_in(base, &copied, at(0x104), at(0x106), &[(0x104, 9)]).is_empty());
        for find in [stale_pages_searched, stale_pages_linear] {
            assert_eq!(find(base, &copied, at(0x100), at(0x104), &written), [0x101, 0x102]);
            assert_eq!(find(base, &copied, at(0x101) + 8, at(0x101) + 16, &[]), [0x101]);
            assert!(find(base, &copied, at(0x104), at(0x106), &[(0x104, 9)]).is_empty());
            // Pages written before the copy's first, between those of the
            // range, and after its last.
            let copied = [5, 5, 0, 5, 5, 5];
            let sparse = [(0x0f0, 9), (0x0ff, 9), (0x100, 4), (0x103, 9), (0x105, 7), (0x110, 9)];
            assert_eq!(find(base, &copied, at(0x100), at(0x106), &sparse), [0x102, 0x103, 0x105]);
        }
    }

    /// The walk finds the pages one search a page did, on random copies,
    /// ranges and writes, ranges that begin before the copy or end after it
    /// among them.
    #[test]
    fn the_walk_finds_the_pages_the_searches_did() {
        let mut seed = 23u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize
        };
        for round in 0..2000 {
            let base = 0x100 + random() % 8;
            let mut copied = Vec::new();
            for _ in 0..random() % 40 {
                copied.push(if random() % 5 == 0 { 0 } else { 1 + (random() % 9) as u64 });
            }
            let mut written: Vec<(usize, u64)> = Vec::new();
            for page in 0x0f8..0x140 {
                if round % 7 != 0 && random() % 3 == 0 {
                    written.push((page, (random() % 11) as u64));
                }
            }
            let a = 0x0f8 * PAGE + random() % (0x40 * PAGE);
            let e = a + 1 + random() % (0x30 * PAGE);
            assert_eq!(
                stale_pages_linear(base, &copied, a, e, &written),
                stale_pages_searched(base, &copied, a, e, &written),
                "round {round}"
            );
        }
    }
}

/// Copies of windows outside buffers let go since the start, and their
/// bytes.
static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory line: the windows let go since the start and their
/// bytes, and of the bytes of the windows alive, how many lie between the
/// lowest and the highest address ever asked for in each.
#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

/// For the memory line, of the windows alive: the bytes of their pages
/// ever copied from title memory (the rest of each window is memory the
/// host zeroed and nothing read: what a window made no bigger than what is
/// read would not hold); the windows a descriptor slot shows and their
/// bytes (they stay until the title writes the slot again); the windows a
/// list or a pass over the heap holds and their bytes; the windows asked
/// for without a length (root views, which keep the 4 MiB grid) and their
/// bytes; and the window grid in bytes ([`window`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 8] {
    let mut out = [0u64; 8];
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let copied = s.copied_look();
        let pages = copied.iter().filter(|&&at| at != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out[7] = window();
    out
}

/// Lets go of the copies of windows outside buffers that nothing names any
/// more. They were never freed, and the world's streaming keeps asking for
/// new ones: 648 windows (2.8 GB) when the cutscene began, 974 (4.3 GB)
/// eight minutes later (run 24). A window goes when
/// - only the table of windows holds its copy: no list not yet reset reads
///   or writes it, no pass over the heap keeps its range, no submission is
///   comparing it;
/// - only the copy holds its host buffer: no descriptor slot views it (a
///   slot keeps the buffer it views, `HostHeap::kept`), so no draw can read
///   it through a slot made earlier;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next read of that memory makes a new copy and copies the window
/// again. Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    const IDLE_FRAMES: u64 = 4;
    // Before the copies: their table may be empty while the pool is not.
    let_go_idle_snapshots();
    let idle = |s: &Arc<Shadow>, idle_ms: u64| {
        Arc::strong_count(s) == 1
            && !s.left_on_card.load(Ordering::Relaxed)
            && {
                // (A thread that let go of it after noting its use: seen.)
                std::sync::atomic::fence(Ordering::Acquire);
                crate::host::long_ago(s.used.load(Ordering::Relaxed), idle_ms, IDLE_FRAMES)
            }
            && crate::host::references(&s.buffer) == 1
    };
    let gone: Vec<Arc<Shadow>> = {
        // With [`memo_on`]: looked for under the shared lock first, so that
        // the count threads remember windows by moves only when one goes.
        if memo_on() {
            let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
            if map.is_empty() {
                return;
            }
            let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
            if !map.values().any(|s| idle(s, idle_ms)) {
                return;
            }
        }
        // Held from the look to the removal: `loose` hands a copy out
        // under the same lock, so none is handed out in between; a thread
        // that took one it remembered ([`MEMO`]) holds it now, or finds
        // the count moved and lets it go.
        let mut map = loose_write();
        std::sync::atomic::fence(Ordering::SeqCst);
        if map.is_empty() {
            return;
        }
        let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
        let idle: Vec<(u64, u64)> = map
            .iter()
            .filter(|(_, s)| idle(s, idle_ms))
            .map(|(key, _)| *key)
            .collect();
        let gone: Vec<Arc<Shadow>> = idle.into_iter().filter_map(|key| map.remove(&key)).collect();
        if !gone.is_empty() {
            LOOSE_MOVED.fetch_add(1, Ordering::SeqCst);
        }
        gone
    };
    if !gone.is_empty() {
        let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
        crate::host::trail(|| {
            format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
        });
    }
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        // Nothing runs now and nothing names it: freed at once unless a
        // submission is running after all.
        crate::host::retire(shadow);
    }
}

/// For the memory line: host copies alive and their bytes, of them the
/// windows of memory outside buffers and their bytes, and the snapshot
/// buffers kept for reuse and the bytes they reserve.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        // Each copy once: a window may stand under several keys.
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        (pool.len() as u64, pool.iter().map(|v| v.capacity() as u64).sum::<u64>())
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent mapping
// written only on the submitting thread.
unsafe impl Send for Shadow {}
// SAFETY: as above.
unsafe impl Sync for Shadow {}

/// Whether looks at a copy's page stamps (`Shadow::copied`) that change
/// nothing take its lock shared (`VICTORY_COPIED_SHARED=1`; off by default;
/// also by `VICTORY_AB`): the clean checks (`Shadow::nothing_new`), the
/// stale-page looks under shaders' writes, and two diagnostics. Changes take
/// it exclusive either way; off, the looks do too, as when it was a mutex.
///
/// No change runs beside a shared look, so every answer is the same.
/// `ranged`, locked inside `copied`'s lock, is changed only under the
/// exclusive one (`Shadow::copy_stale`), so a shared look that then locks it
/// sees the pair as one change left it. The gain is only where looks at the
/// same copy meet: the pieces of one copy taken side by side, and helpers'
/// clean checks of the same copy. Our flush spans are one per copy, so it is
/// likely smaller here than El1xr's.
///
/// Ported from kylepelham/El1xr 604d12128d00 (`VICTORY_COPIED_SHARED`,
/// `shadow_copied_shared.rs`). El1xr measured batch_flush -0.6 ms and prep
/// -0.55 ms a frame (batch 5J, RTX 5090 / Ryzen 9 9950X3D), where clean
/// checks were 8,835 calls and 17 ms a frame over all threads, the plans
/// waiting on the lock 1 ms of their 2.5 (5g).
fn copied_shared() -> bool {
    crate::asked!("VICTORY_COPIED_SHARED")
}

/// A look at a copy's page stamps ([`Shadow::copied_look`]).
enum CopiedLook<'a> {
    Shared(std::sync::RwLockReadGuard<'a, Vec<u64>>),
    Alone(std::sync::RwLockWriteGuard<'a, Vec<u64>>),
}

impl std::ops::Deref for CopiedLook<'_> {
    type Target = Vec<u64>;

    fn deref(&self) -> &Vec<u64> {
        match self {
            CopiedLook::Shared(held) => held,
            CopiedLook::Alone(held) => held,
        }
    }
}

impl Shadow {
    /// `copied`, to look at and not change: shared with [`copied_shared`],
    /// else exclusive.
    fn copied_look(&self) -> CopiedLook<'_> {
        if copied_shared() {
            CopiedLook::Shared(self.copied.read().unwrap_or_else(|e| e.into_inner()))
        } else {
            CopiedLook::Alone(self.copied.write().unwrap_or_else(|e| e.into_inner()))
        }
    }

    /// The host GPU address of a title address inside the buffer.
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// The title memory the copy is of: its start and length.
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    /// The offset of a title address in the copy, if it lies in it.
    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address.checked_sub(self.start).filter(|&at| at < self.len)
    }

    /// Bytes from a title address to the buffer's end.
    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    /// Whether the memory behind the copy turned out not to be write-watched:
    /// every refresh then copies its whole range.
    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    /// Whether the memory behind the copy is known to be write-watched by the
    /// kernel: not view memory (guarded), not unknown, not unwatched
    /// (`crate::host::warming`).
    pub(crate) fn plainly_watched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == 1
    }

    /// Whether a submission asks the kernel about the copy's ranges ahead:
    /// not of memory that is not watched, nor of view memory, which the
    /// kernel would refuse (and with it the ranges asked about together).
    pub(crate) fn asked_ahead(&self) -> bool {
        let watched = self.watched.load(Ordering::Relaxed);
        watched != NOT_WATCHED && (watched != GUARDED || !crate::watch::light())
    }

    /// The copy's own number (see the field).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Whether it is no copy but title memory in place (`crate::inplace`).
    pub(crate) fn in_place(&self) -> bool {
        self.place.is_some()
    }

    /// Offset of a title address from the buffer's start.
    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start + self.place.as_ref().map_or(0, |place| place.1)
    }

    /// Title memory `[start, start + len)` in place: `placed` is a buffer
    /// over it in a heap opened on it. Shaped as a copy so that everything
    /// that binds, views or keeps a copy works on it unchanged; what
    /// copies does nothing ([`Shadow::update`], [`Shadow::gpu_writes`]).
    fn placed(placed: crate::inplace::Placed, start: u64, len: u64, window: bool) -> Shadow {
        crate::host::name(&placed.buffer, || format!("title memory {start:#x}+{len:#x} in place"));
        let mut shadow = Shadow::new(placed.buffer, start as *mut u8, placed.gpu, start, len);
        // Not a copy: not counted with them, and nothing asks what the
        // title wrote there.
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(len, Ordering::Relaxed);
        count_small(len, false);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.place = Some((placed.heap, placed.bias));
        shadow
    }

    /// Brings `len` bytes at `address` up to date when `list` is submitted,
    /// and keeps the copy alive until the list is reset.
    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        let _refresh = crate::slow_calls::part(crate::slow_calls::Part::Refresh);
        let len = len.min(self.start + self.len - address);
        list.defer_refresh(self, address as usize, len as usize);
    }

    /// Where the copy's bytes are on the CPU ([`Shadow::data`]'s field).
    fn data(&self) -> *mut u8 {
        self.data.load(Ordering::Acquire)
    }

    /// The bytes of the host buffer.
    pub(crate) fn width(&self) -> u64 {
        // SAFETY: a live buffer.
        *self.width.get_or_init(|| unsafe { self.buffer.GetDesc() }.Width)
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        count_small(len, true);
        Shadow {
            landings: Mutex::default(),
            landing: Default::default(),
            width: Default::default(),
            buffer,
            data: std::sync::atomic::AtomicPtr::new(data),
            gpu,
            start,
            len,
            copied: RwLock::new(vec![0; pages as usize]),
            ranged: Mutex::default(),
            ranged_moved: AtomicU64::new(1),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            pending_any: std::sync::atomic::AtomicBool::new(false),
            flights: Mutex::default(),
            before: Mutex::default(),
            merging: RwLock::default(),
            kept: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            written: Default::default(),
            left_on_card: Default::default(),
            wc: Default::default(),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            card: None,
            window: false,
            changes_only: Default::default(),
            mapped: false,
            bar: std::ptr::null_mut(),
            place: None,
            stamp: Default::default(),
            merge: None,
            #[cfg(feature = "diagnostics")]
            bus: Default::default(),
        }
    }

    /// `[address, address + len)` cut to the buffer, as offsets in the copy.
    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

    /// Shaders of `list` may write `[address, address + len)` of the copy
    /// (unordered access): after the list's submission has run, the range
    /// is copied back into title memory, where the title reads it; until
    /// then no refresh copies title memory over it. Call after the
    /// [`Shadow::refresh`] that gives the shaders the title's data.
    ///
    /// shortcut: what shaders wrote is found by keeping the range's bytes
    /// before the submission (a copy per declared range and submission);
    /// a GPU-side dirty mask would save that if big ranges make it slow.
    pub(crate) fn gpu_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.declared_writes(list, address, len, false);
    }

    /// [`Shadow::gpu_writes`] for a range a shader's view declares (a
    /// buffer view or a root view bound for unordered access), not a copy's
    /// destination: with `VICTORY_GPU_READ_ONLY_NO_BACK` the parts of it in
    /// memory the console has the GPU read only are left out
    /// (`crate::wc::gpu_read_only_no_back`). Views reach over the 32-bit
    /// graphics heap's read-only parts though no shader on the console can
    /// write there.
    pub(crate) fn shader_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.declared_writes(list, address, len, true);
    }

    /// [`Shadow::gpu_writes`]; `by_shader`: [`Shadow::shader_writes`].
    fn declared_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64, by_shader: bool) {
        // In place the shaders write title memory itself: no snapshot, no
        // compare, nothing to copy back, and no wait on its account.
        // shortcut: another host copy of the same bytes (a title buffer
        // inside this one with a copy of its own, a texture in it) is not
        // told: the card's writes are not seen by write watching.
        if self.place.is_some() {
            return;
        }
        self.card_declared();
        if self.card_thin() {
            // Left thin for want of memory: what its shaders write stays on
            // the card, as for write-combined memory below.
            self.left_on_card.store(true, Ordering::Relaxed);
            return;
        }
        self.written.store(true, Ordering::Relaxed);
        if self.mapped {
            let n = rebar::MAPPED_WRITTEN.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    start = format_args!("{:#x}", self.start),
                    len = self.len,
                    so_far = n,
                    "a shader is declared to write a window in card memory the CPU maps (VICTORY_WINDOWS_BAR_MB): its snapshot and \
                     copy-back read that memory, slowly (VICTORY_REBAR_WINDOWS gives such windows a side in the PC's memory)"
                );
            }
        }
        let len = len.min(self.left(address));
        // Big ranges of write-combined title memory, which the title's CPU
        // does not read (`VICTORY_WC_NO_BACK`, `crate::wc`): what shaders
        // write stays on the card, with no snapshot, compare, fetch or
        // merge. Only while the memory is watched: a copy whose memory is
        // not is copied whole at every refresh, over what they wrote.
        if self.card.is_some()
            && matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED)
            && crate::wc::left_on_card(&self.wc, self.start, self.len, address, len)
        {
            self.left_on_card.store(true, Ordering::Relaxed);
            // Booked when the submission runs, for the reads that land on
            // it (`VICTORY_WC_READS`, `VICTORY_WC_BACK_ON_READ`).
            if crate::wc::reads_counted() {
                list.defer_left(self, address as usize, len as usize);
            }
            return;
        }
        // A big range over memory of more than one class, such as a view
        // over the 32-bit graphics heap (`VICTORY_WC_PIECES`,
        // `crate::wc::pieces`): its write-combined pieces stay on the card
        // as above, the rest is copied back.
        if self.card.is_some()
            && matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED)
            && let Some((left, back)) = crate::wc::pieces::cut_by_class(&self.wc, self.start, self.len, address, len)
        {
            self.left_on_card.store(true, Ordering::Relaxed);
            if crate::wc::reads_counted() {
                for &(from, to) in &left {
                    list.defer_left(self, from as usize, (to - from) as usize);
                }
            }
            for (from, to) in back {
                self.declared_back(list, from, to - from, by_shader);
            }
            return;
        }
        self.declared_back(list, address, len, by_shader);
    }

    /// [`Shadow::declared_writes`]: `[address, address + len)` is copied
    /// back once the list has run.
    fn declared_back(self: &Arc<Self>, list: &HostList, address: u64, len: u64, by_shader: bool) {
        // What lies outside memory the console has the GPU read only, with
        // `VICTORY_GPU_READ_ONLY_NO_BACK` (another fork).
        if by_shader && let Some(parts) = crate::wc::shader_writable(address, len) {
            for (from, to) in parts {
                list.defer_gpu_write(self, from as usize, (to - from) as usize);
            }
            return;
        }
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    /// At submission, after the range's refresh: a submitted list's shaders
    /// write this range. Its bytes are kept to tell later what the GPU wrote:
    /// one snapshot per copy and submission, each byte taken once, when the
    /// first range holding it is declared (the world declares overlapping
    /// views of its 174 MB heap dozens of times, from different offsets: a
    /// snapshot grown to cover each was copied whole every time), in reused
    /// memory (fresh snapshots cost ~2.3 million page faults per world
    /// frame).
    pub(crate) fn writing(&self, address: usize, len: usize) {
        if self.place.is_some() {
            return;
        }
        self.card_declared();
        // (Left thin for want of memory: nothing to compare with.)
        if self.card_thin() {
            self.left_on_card.store(true, Ordering::Relaxed);
            return;
        }
        // (Ranges shaders pick are declared here alone, `crate::picked`: a
        // copy whose card side the CPU writes, [`rebar`], is told too.)
        if !self.bar.is_null() {
            self.written.store(true, Ordering::Relaxed);
        }
        let range = (address, address + len);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // (before any range is added below; a range already there leaves it set)
        self.pending_any.store(true, Ordering::Release);
        // With the copy-back on its own thread: counted for this submission
        // (once), whether or not an earlier one still holds the range.
        if relay() {
            self.flights.lock().unwrap_or_else(|e| e.into_inner()).declare(range, PREPARED.load(Ordering::Relaxed));
        }
        // Dispatches declare the same ranges thousands of times.
        if pending.contains(&range) {
            return;
        }
        // In the card's memory: no snapshot. What shaders wrote is found on
        // the card (`Host::card_before` reads the declared ranges from the
        // lists).
        if self.card.is_some() {
            pending.push(range);
            return;
        }
        // The parts no declared range holds yet: their bytes are taken now,
        // just after the range's refresh (a part declared earlier has not
        // been refreshed since, and keeps the bytes taken then).
        let mut parts = vec![self.inside(address, len)];
        for &(a, e) in pending.iter() {
            let (a, e) = self.inside(a, e - a);
            let mut rest = Vec::with_capacity(parts.len() + 1);
            for (from, to) in parts {
                if e <= from || a >= to {
                    rest.push((from, to));
                    continue;
                }
                if from < a {
                    rest.push((from, a));
                }
                if e < to {
                    rest.push((e, to));
                }
            }
            parts = rest;
        }
        pending.push(range);
        let taken: usize = parts.iter().map(|&(from, to)| to.saturating_sub(from)).sum();
        BACK_CLASS[usize::from(!self.window)].fetch_add(taken as u64, Ordering::Relaxed);
        let total = self.len as usize;
        let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = before.get_or_insert_with(|| pooled(total));
        if keeps() {
            // Piece by piece, and only the pieces not known current. A
            // piece the part holds whole is current from now on; of a
            // piece it holds partly only the part's bytes are taken, as
            // without the switch, and it is taken again next time (the
            // rest of it may belong to a range declared earlier, whose
            // bytes stay as they were taken).
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if kept.0.is_empty() {
                kept.0 = vec![false; self.pieces(0, total.max(1)).end];
            }
            for (from, to) in parts {
                if from >= to {
                    continue;
                }
                for piece in self.pieces(from, to) {
                    if kept.0[piece] {
                        continue;
                    }
                    let (lo, hi) = self.piece(piece);
                    let whole = from <= lo && hi <= to;
                    let (lo, hi) = (lo.max(from), hi.min(to));
                    // SAFETY: as below; `hi <= total`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(self.data().add(lo), snapshot.as_mut_ptr().add(lo), hi - lo);
                    }
                    kept.0[piece] = whole;
                }
            }
            return;
        }
        if wide_back() {
            // Noted, and taken with the submission's other snapshots when
            // its refreshes are done (`take_snapshots`): the range is
            // declared from here on, so nothing changes its bytes before
            // then. The snapshot's memory stays where it is until the
            // range is done with (`copy_back_done`).
            let mut snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
            let (data, snapshot) = (self.data() as usize, snapshot.as_mut_ptr() as usize);
            snaps.extend(parts.into_iter().filter(|&(from, to)| from < to).map(|(from, to)| (data + from, snapshot + from, to - from)));
            return;
        }
        for (from, to) in parts {
            if from < to {
                // SAFETY: the copy's mapping and the snapshot's allocation
                // (`pooled`) both hold `total` bytes, and `to <= total`.
                unsafe {
                    copy_wide(self.data().add(from), snapshot.as_mut_ptr().add(from), to - from);
                }
            }
        }
    }

    /// After the submission ran: copies the bytes its shaders wrote back
    /// into title memory (unmapped pages left alone), and only those: the
    /// title's threads write the same buffers while the GPU runs (its
    /// command memory shares the big GPU heap with what shaders write), and
    /// putting back the copy's older bytes there broke the title's own
    /// records (a fence list read as -1, title+0x4e9b54a). Returns the bytes
    /// written. The range must lie in ranges declared with
    /// [`Shadow::writing`] and not yet done: `Host::execute` passes the
    /// union of a submission's ranges, each byte once, then calls
    /// [`Shadow::copy_back_done`].
    pub(crate) fn copy_back(&self, address: usize, len: usize) -> usize {
        self.copy_back_with(address, len, None)
    }

    /// [`Shadow::copy_back`]; `found`, if given, is the pieces of the range
    /// that differ from the snapshot, found beforehand ([`find_all`]).
    pub(crate) fn copy_back_with(&self, address: usize, len: usize, found: Option<Vec<(usize, usize)>>) -> usize {
        if self.place.is_some() {
            return 0;
        }
        let snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let mut written = 0;
        let (from, to) = self.inside(address, len);
        let start = self.start as usize;
        self.compared(from, to);
        if let Some(before) = &*snapshot
            && from < to
        {
            // SAFETY: `writing` set the snapshot's bytes of every declared
            // range, at the copy's offsets.
            let before = unsafe { std::slice::from_raw_parts(before.as_ptr().add(from), to - from) };
            // By 64 KiB piece: the copy compared with its bytes before the
            // submission (on several threads: gigabytes a frame, bound by
            // memory speed), title memory read only where the GPU wrote.
            #[cfg(feature = "diagnostics")]
            let scanning = std::time::Instant::now();
            let differing = match found {
                Some(found) => found,
                None => self.differing(from, to, before),
            };
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackScanUs, scanning.elapsed().as_micros() as u64);
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            // Where the copy changes (the GPU wrote, and below the title's
            // bytes come in), a kept snapshot is no longer current.
            for &(at, n) in &differing {
                self.changed(at, at + n);
            }
            // Sized to each stretch read (`back_piece`): a zeroed 64 KiB per
            // range, most of whose ranges differ nowhere, was most of the
            // work for small ranges.
            let (mut title, mut mask, mut runs) = (Vec::new(), Vec::new(), Vec::new());
            for (at, n) in differing {
                // SAFETY: inside the mapping; only the submitting thread
                // writes it.
                let host = unsafe { std::slice::from_raw_parts_mut(self.data().add(at), n) };
                let old = &before[at - from..at - from + n];
                let read = |first: usize, title: &mut [u8]| crate::host::read_into((start + at + first) as *const u8, title);
                let Some((first, n)) = back_piece(host, old, &mut title, &mut mask, &mut runs, read) else {
                    continue;
                };
                // Title memory as read, beside it with the card's bytes put
                // in: only the dwords that differ are written.
                let was: Vec<u8> = title.iter().zip(&mask).map(|(now, changed)| now ^ changed).collect();
                if !runs.is_empty() {
                    written += put_changed(start + at + first, &was[..n], &title[..n]);
                }
            }
            // Our write shows as a title write at the copy's next refresh,
            // which copies those pages once more (some dozens of MB a
            // frame). Asking about the whole range here, to note them
            // current, cost more: 19-31 askings a frame over 110-174 MB of
            // view memory, each a walk of its guards.
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BackSyncUs, syncing.elapsed().as_micros() as u64);
        }
        written
    }

    /// Offsets `[from, to)` of the copy are compared with the snapshot: for
    /// the frame line's counts.
    fn compared(&self, from: usize, to: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackCompared, (to - from) as u64);
        let (bytes, ranges) = if self.window { (2, 5) } else { (3, 6) };
        BACK_CLASS[bytes].fetch_add((to - from) as u64, Ordering::Relaxed);
        BACK_CLASS[ranges].fetch_add(1, Ordering::Relaxed);
        if !self.window && self.len >= 1 << 20 {
            BACK_CLASS[4].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
    }

    /// [`relay`]: the declared range `[address, address + len)` of a copy
    /// in the PC's memory is about to be looked through
    /// (`crate::shadow::find_all`) by the thread that settles: counted as
    /// [`Shadow::copy_back_with`] counts it.
    pub(crate) fn relay_compared(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        self.compared(from, to);
    }

    /// [`relay`], for a copy in the PC's memory: offsets `[at, at + n)`
    /// are a 64 KiB piece of a declared range that differed from the
    /// snapshot when it was looked through. What the card wrote there
    /// since the snapshot was last brought up goes into title memory, from
    /// the first to the last such byte, and into the snapshot, so that the
    /// next flight's merge finds only what the card writes from now on.
    /// The copy is read once and never written: a later flight's shaders
    /// may be writing it at this moment. Under the snapshot's lock, which
    /// [`Shadow::merge_under_writes`] holds while it reads title memory
    /// and puts the title's bytes into the copy and the snapshot: the two
    /// never see each other half done. `now` and `title` are scratch
    /// memory. Returns the bytes written to title memory.
    pub(crate) fn relay_merge(&self, at: usize, n: usize, now: &mut Vec<u8>, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let mut snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let Some(before) = snapshot.as_mut() else {
            return 0;
        };
        now.clear();
        now.reserve(n);
        // SAFETY: inside the copy's mapping (checked above), read into
        // room just reserved; the card may write the mapping meanwhile, and
        // each byte read is one it held at some moment.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data().add(at), now.as_mut_ptr(), n);
            now.set_len(n);
        }
        // SAFETY: the snapshot's allocation holds the copy's length
        // (`writing`), and these offsets are in a range declared and not
        // done with, whose bytes it holds; nothing else touches them
        // without the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(before.as_mut_ptr().add(at), n) };
        let Some(first) = first_difference(now, held) else {
            return 0;
        };
        let last = last_difference(now, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (now, held) = (&now[first..=last], &mut held[first..=last]);
        title.clear();
        title.resize(n, 0);
        // Title memory not there: looked at again when the next flight
        // that declared the range lands (the snapshot stays as it is).
        if !crate::host::read_into((start + at) as *const u8, title) {
            return 0;
        }
        let was = title.clone();
        if !merge_piece(now, held, title) {
            return 0;
        }
        put_changed(start + at, &was, title)
    }

    /// The 64 KiB pieces (cut at multiples of 64 KiB of title memory) of
    /// `[from, to)` of the copy that differ from `before` (the bytes from
    /// `from` on), as (offset, bytes) in order; compared on several threads
    /// when the range is big.
    fn differing(&self, from: usize, to: usize, before: &[u8]) -> Vec<(usize, usize)> {
        let (start, data) = (self.start as usize, self.data() as usize);
        let scan = |a: usize, b: usize| -> Vec<(usize, usize)> {
            let mut found = Vec::new();
            let mut at = a;
            while at < b {
                let n = (PIECE - (start + at) % PIECE).min(b - at);
                // SAFETY: inside the mapping, which nothing writes while a
                // submission's results are compared.
                let host = unsafe { std::slice::from_raw_parts((data + at) as *const u8, n) };
                if host != &before[at - from..at - from + n] {
                    found.push((at, n));
                }
                at += n;
            }
            found
        };
        const PER_THREAD: usize = 16 << 20;
        let threads = ((to - from) / PER_THREAD).clamp(1, 8);
        if threads == 1 {
            return scan(from, to);
        }
        // Cut on piece boundaries, so that every thread sees whole pieces.
        let cut = |i: usize| {
            if i == threads {
                return to;
            }
            let at = from + (to - from) / threads * i;
            (at - (start + at) % PIECE).max(from)
        };
        let scan = &scan;
        std::thread::scope(|s| {
            let parts: Vec<_> = (0..threads)
                .map(|i| {
                    let (a, b) = (cut(i), cut(i + 1));
                    s.spawn(move || scan(a, b))
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|part| match part.join() {
                    Ok(found) => found,
                    Err(panic) => std::panic::resume_unwind(panic),
                })
                .collect()
        })
    }

    /// After [`Shadow::copy_back`] of a submission's ranges: every submitted
    /// step that declared one of `ranges` (`(address, end)`, as declared) is
    /// done with it (one submission runs at a time), and the snapshot with
    /// the last range.
    ///
    /// With [`relay`] several submissions may hold a range: `ranges` are
    /// those of one of them (each once), and a range is done with when the
    /// last submission that declared it is ([`Flights`]).
    pub(crate) fn copy_back_done(&self, ranges: &[(usize, usize)]) {
        if self.place.is_some() {
            return;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if relay() {
            let free = self.flights.lock().unwrap_or_else(|e| e.into_inner()).done(ranges);
            pending.retain(|r| free.binary_search(r).is_err());
        } else {
            pending.retain(|r| !ranges.contains(r));
        }
        self.pending_any.store(!pending.is_empty(), Ordering::Release);
        if !pending.is_empty() || self.card.is_some() {
            return;
        }
        if keeps() {
            // Kept for the next submission, if it is worth it (a megabyte
            // or more) and there is room.
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if !kept.1 && self.len >= 1 << 20 {
                if KEPT_BYTES.fetch_add(self.len, Ordering::Relaxed) + self.len <= kept_most() {
                    kept.1 = true;
                } else {
                    KEPT_BYTES.fetch_sub(self.len, Ordering::Relaxed);
                }
            }
            if kept.1 {
                return;
            }
            // Given back: nothing of it is current next time. (The lock
            // on the pieces ends here: `copy_back` takes it while it holds
            // the snapshot's.)
            kept.0.clear();
        }
        if let Some(bytes) = self.before.lock().unwrap_or_else(|e| e.into_inner()).take() {
            give_back(bytes);
        }
    }

    /// The 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
    /// [`Shadow::differing`] cuts them) that hold offsets `[from, to)` of
    /// the copy; `from < to`.
    fn pieces(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        pieces_of(self.start as usize, from, to)
    }

    /// The offsets in the copy that piece `piece` holds.
    fn piece(&self, piece: usize) -> (usize, usize) {
        piece_at(self.start as usize, self.len as usize, piece)
    }

    /// The copy's bytes at offsets `[from, to)` change: a kept snapshot is
    /// not current there any more.
    fn changed(&self, from: usize, to: usize) {
        if !keeps() || from >= to {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.0.is_empty() {
            return;
        }
        for piece in self.pieces(from, to) {
            kept.0[piece] = false;
        }
    }

    /// Whether shaders of a submission not yet copied back may be writing
    /// the copy.
    pub(crate) fn writes_pending(&self) -> bool {
        self.pending_any.load(Ordering::Acquire) && !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Whether one of those submissions may be writing in title memory
    /// `[from, to)`.
    pub(crate) fn writes_pending_in(&self, from: usize, to: usize) -> bool {
        self.pending_any.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from)
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would leave
    /// title bytes behind: a range shaders may be writing holds a page the
    /// title wrote since the copy last took it. The answer comes from the
    /// write-watch journal alone, as the submission's one asking left it
    /// (`crate::watch::asked`); where the journal cannot say (memory not
    /// write-watched, a range not asked about) it is yes. A page the copy
    /// never took whole counts as written if the title ever wrote it.
    ///
    /// For submissions sent to the card without a wait
    /// (`crate::host::late`): the ranges are those of flights in the air,
    /// which are then settled before this refresh.
    pub(crate) fn stale_under_writes(&self, address: usize, len: usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return true;
        }
        let base = start / PAGE;
        let copied = self.copied_look();
        busy.into_iter().any(|(a, e)| match crate::watch::asked(a, e) {
            Some((_, written)) => !stale_pages_in(base, &copied, a, e, &written).is_empty(),
            None => true,
        })
    }

    /// Where [`Shadow::stale_under_writes`] says yes: puts the bytes the
    /// title changed into the copy, in the ranges shaders may be writing,
    /// and only those bytes, so that what the shaders write beside them
    /// stays (`crate::host::late_exact`). For each page of such a range
    /// that the title wrote since the copy last took it, title memory as
    /// it is now is compared with what the copy held when the range was
    /// given to the shaders: the copy's CPU side for a copy in the card's
    /// memory (the changed runs go up before the next submission, each a
    /// copy of its own bytes, `runs_left` of them at most), the snapshot
    /// for the others (the changed bytes go into the copy and into the
    /// snapshot, so the compare after the card ran takes them for the
    /// title's and not the shaders').
    ///
    /// Whether the caller must still settle the flights: the journal
    /// cannot say what was written, a snapshot is missing, or `runs_left`
    /// ran out. Pages done before that stay done.
    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            note_stale(0);
            return true;
        }
        // The declared ranges overlap (views of the title's whole heap from
        // dozens of offsets): as one range each page is asked about and
        // compared once. Every byte of it is in a declared range, and of a
        // copy in the PC's memory in the snapshot.
        let busy = if crate::watch::light() { joined(busy) } else { busy };
        let base = start / PAGE;
        for (a, e) in busy {
            // As the refresh itself asks (`update_free`): the journal if
            // the submission's asking covered the range, else the kernel,
            // else the guards. The journal alone said nothing for copies
            // of view memory, which is guarded and not write-watched, and
            // those were all of run 99's cases: the flights were settled
            // 4-5 times a frame for "0 pages looked at".
            let Some((now, written)) = crate::watch::writes(a, e, true) else {
                note_stale(1);
                return true;
            };
            // With each stale page's asking it was taken at (0: never),
            // read under the same lock as the list ([`under_parts`]).
            let (stale, took): (Vec<usize>, Vec<u64>) = {
                let copied = self.copied_look();
                let stale = stale_pages_in(base, &copied, a, e, &written);
                let took = if under_parts() { stale.iter().map(|&page| copied.get(page - base).copied().unwrap_or(0)).collect() } else { Vec::new() };
                (stale, took)
            };
            if stale.is_empty() {
                continue;
            }
            // The parts of each page the title wrote since the copy took it:
            // all of them for a page never taken, which has nothing to
            // compare by, and without the switch.
            let parts: Vec<u16> = if under_parts() {
                let seen: Vec<(usize, u64)> = (0..stale.len()).filter(|&i| took[i] != 0).map(|i| (stale[i], took[i])).collect();
                let mut answers = crate::watch::parts_written(&seen).into_iter();
                (0..stale.len()).map(|i| if took[i] == 0 { u16::MAX } else { answers.next().unwrap_or(u16::MAX) }).collect()
            } else {
                vec![u16::MAX; stale.len()]
            };
            if self.card.is_some() {
                crate::host::sends_copied();
            }
            // The lock of the copy's reference (the snapshot, or the
            // CPU's side of a copy in the card's memory), from before
            // title memory is read until the title's bytes are in: with
            // the copy-back on its own thread ([`relay`]) that thread
            // puts what the card wrote into title memory and into the
            // reference under the same lock, and a page read before
            // such a merge and compared after it would take the card's
            // bytes for the title's. (First, of a copy merged on the card,
            // the passes in the air given a word of it: `crate::host::merge`.)
            crate::host::merge::copy_writing(self, a - start, e - start);
            let merging = self.merging.write().unwrap_or_else(|e| e.into_inner());
            let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
            let held = if self.card.is_some() {
                self.data() as usize
            } else {
                before.as_mut().map_or(0, |snapshot| snapshot.as_mut_ptr() as usize)
            };
            if held == 0 {
                note_stale(3);
                return true;
            }
            // A page's part in the range, compared and put in: the runs it
            // changed; none for a page that is not there (left as it is, and
            // looked at again next time) or that had too many.
            type Done = Option<Vec<(usize, usize)>>;
            let left = std::sync::atomic::AtomicI64::new(*runs_left as i64);
            let over = std::sync::atomic::AtomicBool::new(false);
            let done: Vec<Mutex<Done>> = stale.iter().map(|_| Mutex::new(None)).collect();
            let page_of = |i: usize| -> (usize, usize) { ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e)) };
            let one = |i: usize| {
                let (lo, hi) = page_of(i);
                if lo < hi && !over.load(Ordering::Relaxed) {
                    self.card_fused_drop(lo - start, hi - start);
                    // SAFETY: the reference holds the copy's bytes at the
                    // copy's offsets, and these are in a declared range; the
                    // locks held above keep out what else writes them, and
                    // no two pages are the same.
                    let runs = unsafe { self.merge_page_under_writes(lo, hi - lo, held as *mut u8, &left, parts[i]) };
                    match runs {
                        Ok(runs) => *done[i].lock().unwrap_or_else(|e| e.into_inner()) = runs,
                        Err(()) => over.store(true, Ordering::Relaxed),
                    }
                }
            };
            // (Not on the threads of `wide`: the thread that waits there
            // takes whatever work comes, and a landing's takes the lock.)
            if stale.len() > 2 && under_wide() {
                crate::land::each_under(stale.len(), &one);
            } else {
                (0..stale.len()).for_each(one);
            }
            *runs_left = left.into_inner().max(0) as usize;
            let mut taken = Vec::new();
            for (i, runs) in done.into_iter().enumerate() {
                let Some(runs) = runs.into_inner().unwrap_or_else(|e| e.into_inner()) else {
                    continue;
                };
                let (lo, hi) = ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e));
                MERGED[1].fetch_add(runs.len() as u64, Ordering::Relaxed);
                MERGED[2].fetch_add(runs.iter().map(|r| r.1 as u64).sum(), Ordering::Relaxed);
                self.card_changed_runs(runs.into_iter().map(|(r, m)| (lo - start + r, lo - start + r + m)));
                // Taken, if the range holds all of the page that is in the
                // copy; else the rest of it is the refresh's, which notes
                // only whole pages, and the page is looked at again.
                if lo < hi && (stale[i] * PAGE).max(start) >= a && ((stale[i] + 1) * PAGE).min(end) <= e {
                    taken.push(stale[i]);
                }
            }
            drop(before);
            drop(merging);
            {
                let mut copied = self.copied.write().unwrap_or_else(|e| e.into_inner());
                for page in taken {
                    if let Some(at) = copied.get_mut(page - base) {
                        *at = now;
                    }
                }
            }
            if over.into_inner() {
                note_stale(2);
                return true;
            }
        }
        false
    }

    /// Of [`Shadow::merge_under_writes`]: title memory `[lo, lo + n)`, in one
    /// page, compared with the reference, which begins at `held`, and put in.
    /// The runs that changed, none if it cannot be read, and an error if
    /// there were more to copy one by one than `left`.
    ///
    /// With `parts` not all set ([`under_parts`]) only the 4 KiB parts it
    /// names are read from title memory; the others were not written since
    /// the copy took the page, are the reference's bytes already, and are
    /// taken from it, so they compare the same. A part that cannot be read
    /// leaves the whole page as it is, as an unreadable page does.
    ///
    /// # Safety
    /// The reference holds the copy's length, and nothing else writes these
    /// bytes of it during the call.
    unsafe fn merge_page_under_writes(
        &self,
        lo: usize,
        n: usize,
        held: *mut u8,
        left: &std::sync::atomic::AtomicI64,
        parts: u16,
    ) -> Result<Option<Vec<(usize, usize)>>, ()> {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let title = &mut title[..n];
            let at = lo - self.start as usize;
            // SAFETY: the caller's.
            let held = unsafe { std::slice::from_raw_parts_mut(held.add(at), n) };
            if parts == u16::MAX {
                if !crate::host::read_into(lo as *const u8, title) {
                    return Ok(None);
                }
            } else {
                title.copy_from_slice(held);
                for (a, b) in part_ranges(lo / PAGE, parts, lo, lo + n) {
                    if !crate::host::read_into(a as *const u8, &mut title[a - lo..b - lo]) {
                        return Ok(None);
                    }
                }
            }
            MERGED[0].fetch_add(1, Ordering::Relaxed);
            if self.card.is_some() && crate::host::words_under() && relay() && crate::masked::on() && at.is_multiple_of(4) && n.is_multiple_of(4) {
                // The words that differ, by mask, 4 KiB at a time
                // ([`crate::masked`]): the CPU side takes the title's (where
                // they are the same it holds them already), and no run.
                let was = crate::host::upcheck::on().then(|| held.to_vec());
                let mut masks = Vec::new();
                for (k, (title, held)) in title.chunks(crate::masked::WORDS * 4).zip(held.chunks_mut(crate::masked::WORDS * 4)).enumerate() {
                    if let Some(mask) = crate::masked::Masked::of(at + k * crate::masked::WORDS * 4, title, held) {
                        held.copy_from_slice(title);
                        masks.push(mask);
                    }
                }
                if let Some(was) = was.filter(|_| !masks.is_empty()) {
                    crate::host::upcheck::note(self.id, at, &was, held);
                }
                self.card_masked(masks);
                return Ok(Some(Vec::new()));
            }
            if self.card.is_some() {
                // Whole words go up as pairs, all of them in one
                // dispatch: only what is a copy of its own counts.
                let runs = if crate::host::words_under() { word_runs(lo, title, held) } else { changed_runs(title, held) };
                let own = |&&(r, m): &&(usize, usize)| !crate::host::words_under() || !crate::host::goes_as_words(at + r, m);
                let copies = runs.iter().filter(own).count() as i64;
                if copies > 0 && left.fetch_sub(copies, Ordering::Relaxed) < copies {
                    return Err(());
                }
                let was = (!runs.is_empty() && crate::host::upcheck::on()).then(|| held.to_vec());
                for &(r, m) in &runs {
                    held[r..r + m].copy_from_slice(&title[r..r + m]);
                }
                if let Some(was) = was {
                    crate::host::upcheck::note(self.id, at, &was, held);
                }
                return Ok(Some(runs));
            }
            let runs = changed_runs(title, held);
            for &(r, m) in &runs {
                // SAFETY: inside the copy's mapping. The card may be
                // writing the copy beside these bytes; they are
                // written here and nothing around them.
                unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data().add(at + r), m) };
                held[r..r + m].copy_from_slice(&title[r..r + m]);
            }
            Ok(Some(runs))
        })
    }

    /// At submission: copies what changed of `[address, address + len)`
    /// since it was last copied (all of it if the memory is not
    /// write-watched). Returns the bytes copied.
    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        // In place: the card reads title memory itself.
        if self.place.is_some() {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        if !self.pending_any.load(Ordering::Acquire) {
            return self.update_free(from, to);
        }
        let mut busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .filter(|&(a, e)| a < to && e > from)
            .collect();
        if !busy.is_empty() {
            // Around ranges shaders are writing: the gaps, each as below
            // (in the world most submissions have such ranges; copying the
            // gaps whole cost ~1 s per frame).
            busy.sort_unstable();
            let (mut at, mut bytes) = (from, 0);
            for (a, e) in busy {
                if a > at {
                    bytes += self.update_free(at, a);
                }
                at = at.max(e);
            }
            if at < to {
                bytes += self.update_free(at, to);
            }
            return bytes;
        }
        self.update_free(from, to)
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would copy
    /// nothing, and knows it without asking anything
    /// (`crate::watch::nothing_new`). `false` if it would have to ask.
    pub(crate) fn nothing_new(&self, address: usize, len: usize) -> bool {
        if self.place.is_some() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return true;
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return false;
        }
        // Around ranges shaders are writing the refresh asks gap by gap.
        if self.pending_any.load(Ordering::Acquire) && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from) {
            return false;
        }
        // The copy's stamp first (`VICTORY_REFRESH_STAMPS`): no lock.
        let stamped = checks::stamps_armed() && (checks::stamps_skip() || checks::stamps_checking()) && self.stamped(from, to);
        if stamped && !checks::stamps_checking() {
            checks::count(checks::Count::StampedLooks);
            return true;
        }
        // (Before the journal is read: what is counted later is not in it.)
        let notes = checks::stamps_armed().then(checks::notes);
        let copied = self.copied_look();
        let (kept, memo) = self.ranged_parts(from, to);
        let ranged = kept.max(memo);
        let same = crate::watch::nothing_new(from, to, start / PAGE, &copied, ranged);
        // What the memo of ranges taken whole saved (`VICTORY_RANGE_MEMO`):
        // the look again with the two kept alone, in diagnostics builds only
        // (it reads the journal a second time).
        #[cfg(feature = "diagnostics")]
        if same && memo > kept && !crate::watch::nothing_new(from, to, start / PAGE, &copied, kept) {
            ranges::look_saved(to - from);
        }
        if same && let Some(notes) = notes {
            // (What it leaned on, read with `copied` held: `ranged` changes
            // only under its exclusive lock.)
            let taken = (from / PAGE).checked_sub(start / PAGE).and_then(|first| copied.get(first..to.div_ceil(PAGE) - start / PAGE));
            let (needs, moved) = match taken {
                Some(taken) => self.stamp_needs(taken, ranged),
                None => (u64::MAX, 0),
            };
            self.stamp.set(start, from - start, to - start, notes, needs, moved);
        }
        drop(copied);
        if stamped {
            checks::count(checks::Count::CheckedStamped);
            if !same {
                checks::count(checks::Count::CheckedDiffering);
                // Still held after the journal's look: the stamp says more
                // than the journal. Not held: something changed between the
                // two looks (a fault cleared a block's bit, a note came, the
                // asking ended), and each answered as of its own moment.
                if self.stamped(from, to) {
                    checks::count(checks::Count::CheckedHeld);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if same {
            use crate::copystat::{C, add};
            add(C::Checked, (to - from) as u64);
            add(C::Unchanged, (to - from) as u64);
        }
        same
    }

    /// Whether a refresh of `[address, address + len)` copies nothing by the
    /// copy's stamp alone, with no lock (`VICTORY_REFRESH_STAMPS`, see
    /// [`checks::stamps_skip`]): `false` where the stamp does not say so, or
    /// is not to be trusted now (then [`Shadow::nothing_new`] is asked).
    pub(crate) fn fresh(&self, address: usize, len: usize) -> bool {
        if !checks::stamps_skip() {
            return false;
        }
        if self.place.is_some() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return true;
        }
        matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) && !self.pending_any.load(Ordering::Acquire) && self.stamped(from, to)
    }

    /// Whether the stamp holds `[from, to)` (inside the copy) now: the
    /// journal is whole for it, asked first, as [`Shadow::nothing_new`] asks
    /// it ([`crate::watch::held_now`]), then no note came for its pages since
    /// the stamp was made, nor was the range taken whole it leaned on dropped.
    fn stamped(&self, from: usize, to: usize) -> bool {
        let start = self.start as usize;
        self.stamp.get().is_some_and(|(f, t, _, _)| f <= from - start && to - start <= t)
            && crate::watch::held_now(from, to)
            && self.stamp.holds(start, from - start, to - start, self.ranged_moved.load(Ordering::SeqCst))
    }

    /// For the stamp of a look that found nothing new, with `copied` held:
    /// whether it leaned on `ranged` (`taken`: the look's pages' notes; then
    /// the count of dropped ranges now, else 0), and that count.
    fn stamp_needs(&self, taken: &[u64], ranged: u64) -> (u64, u64) {
        let moved = self.ranged_moved.load(Ordering::SeqCst);
        (if checks::needs_range(taken, ranged) { moved } else { 0 }, moved)
    }

    /// [`Shadow::nothing_new`] of `[address, address + len)` as far as the
    /// copy alone tells it, for a batch of looks under one read of the
    /// journal ([`nothing_new_chunk`], `VICTORY_NOTHING_NEW_BATCH`). Port of
    /// `nothing_new_snap` of trustno1-coder/VIctory-NVIDIA pull request 1373
    /// (qlfu), with the copy's stamp asked first.
    fn nothing_new_snap(&self, address: usize, len: usize) -> Snap {
        if self.place.is_some() {
            return Snap::Skip;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return Snap::Skip;
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return Snap::Update;
        }
        if self.pending_any.load(Ordering::Acquire) && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from) {
            return Snap::Update;
        }
        if checks::stamps_skip() && self.stamped(from, to) {
            checks::count(checks::Count::StampedLooks);
            return Snap::Skip;
        }
        // In the stamps' check every look goes the one way, which checks.
        if checks::stamps_checking() {
            return Snap::Alone;
        }
        let (base, first, last) = (start / PAGE, from / PAGE, to.div_ceil(PAGE));
        let copied = self.copied_look();
        let Some(taken) = first.checked_sub(base).and_then(|offset| copied.get(offset..last - base)) else {
            return Snap::Update;
        };
        let ranged = self.ranged(from, to);
        let (mut least, mut most) = (u64::MAX, 0u64);
        for &at in taken {
            let at = at.max(ranged);
            if at == 0 {
                return Snap::Update;
            }
            (least, most) = (least.min(at), most.max(at));
        }
        if least == u64::MAX {
            return Snap::Skip;
        }
        // (The notes of the copy only grow: what it took then it holds now.)
        let (needs, moved) = if checks::stamps_armed() { self.stamp_needs(taken, ranged) } else { (0, 0) };
        Snap::Check { from, to, least, exact: least == most, needs, moved }
    }

    /// The latest asking after which a range that holds `[from, to)` was
    /// taken whole (0: none is known). The caller holds `copied`'s lock.
    fn ranged(&self, from: usize, to: usize) -> u64 {
        let (kept, memo) = self.ranged_parts(from, to);
        kept.max(memo)
    }

    /// [`Shadow::ranged`] as the two kept ranges say it, and as the memo says
    /// it ([`ranges`]; 0 with `VICTORY_RANGE_MEMO` off).
    fn ranged_parts(&self, from: usize, to: usize) -> (u64, u64) {
        self.ranged.lock().unwrap_or_else(|e| e.into_inner()).holding(from, to)
    }

    /// [`Shadow::update`] of `[from, to)` (inside the buffer) where no
    /// shader writes.
    fn update_free(&self, from: usize, to: usize) -> usize {
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            // (`VICTORY_REFRESH_SCRATCH`: the pages in a buffer the thread keeps.)
            if let Some(copied) = crate::watch::with_writes(from, to, true, |now, written| {
                // (A range whose blocks rest after a write has no guard now.)
                if take_lean() {
                    // (Written only when it changes: `VICTORY_TAKE_LEAN`.)
                    let was = self.watched.load(Ordering::Relaxed);
                    let next = if was == GUARDED || crate::watch::guarded(from, to) { GUARDED } else { 1 };
                    if next != was {
                        self.watched.store(next, Ordering::Relaxed);
                    }
                } else {
                    let guarded = crate::watch::guarded(from, to) || self.watched.load(Ordering::Relaxed) == GUARDED;
                    self.watched.store(if guarded { GUARDED } else { 1 }, Ordering::Relaxed);
                }
                self.copy_stale(from, to, now, written)
            }) {
                self.refresh_check(from, to);
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        self.copy(from, to);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        to - from
    }

    /// Diagnostic (`VICTORY_REFRESH_CHECK=1`; off by default): after a
    /// refresh of `[from, to)` that trusted the write watch or the guards,
    /// the first 256 bytes of every 64 KiB block of it are read from title
    /// memory and compared with the copy. A block that differs on three
    /// refreshes in a row was changed with nothing to tell of it (a write
    /// through another view of its pages, as DirectStorage's page
    /// destinations make) and the card reads old bytes there: said with
    /// the copy and the address. One that differs once is a write of the
    /// title's that arrived between the refresh and the look.
    fn refresh_check(&self, from: usize, to: usize) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_REFRESH_CHECK").is_some_and(|v| v == "1")) || self.merging_now().is_some() {
            return;
        }
        const SAMPLE: usize = 256;
        // Blocks found differing: how many refreshes in a row.
        static DIFFERING: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
        static SAID: AtomicU64 = AtomicU64::new(0);
        let start = self.start as usize;
        let mut title = [0u8; SAMPLE];
        let mut at = from;
        while at < to {
            let n = SAMPLE.min(to - at);
            if crate::host::read_into(at as *const u8, &mut title[..n]) {
                // SAFETY: `[from, to)` lies inside the buffer (`update`),
                // so these bytes are inside the copy's mapping.
                let copy = unsafe { std::slice::from_raw_parts(self.data().add(at - start).cast_const(), n) };
                let mut map = DIFFERING.lock().unwrap_or_else(|e| e.into_inner());
                let map = map.get_or_insert_with(Default::default);
                if copy == &title[..n] {
                    map.remove(&at);
                } else {
                    let times = map.entry(at).or_insert(0);
                    *times += 1;
                    if *times == 3 {
                        let said = SAID.fetch_add(1, Ordering::Relaxed) + 1;
                        if said <= 64 || said.is_power_of_two() {
                            tracing::warn!(
                                said,
                                copy = self.id,
                                copy_start = format_args!("{start:#x}"),
                                copy_bytes = self.len,
                                address = format_args!("{at:#x}"),
                                refreshed = format_args!("{from:#x}..{to:#x}"),
                                on_the_card = self.card.is_some(),
                                window = self.window,
                                "a host copy of title memory is stale after its refresh, three times in a row:                                  the memory changed with nothing to tell of it (VICTORY_REFRESH_CHECK=1)"
                            );
                        }
                    }
                }
            }
            // The first bytes of the next 64 KiB block.
            at = (at / PAGE + 1) * PAGE;
        }
    }

    /// Copies the pages of `[from, to)` written after their last copy
    /// (`written`: last writes by page, in page order; `now`: this
    /// asking), whole pages within the buffer.
    fn copy_stale(&self, from: usize, to: usize, now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let mut copied = self.copied.write().unwrap_or_else(|e| e.into_inner());
        let mut writes = written.iter().peekable();
        // Pages the range holds in part are never noted in `copied`, and
        // were copied again at every refresh of the range, written or not:
        // of the heap's buffer views alone two ends for each of 4,400
        // copies, every frame. A range that was taken whole, and not written
        // since, is as it was.
        // (`VICTORY_RANGE_MEMO`: with the memo's; `_kept`, the two kept
        // alone, for what the memo saved.)
        let (ranged, _kept) = if crate::watch::light() {
            let (kept, memo) = self.ranged_parts(from, to);
            (kept.max(memo), kept)
        } else {
            (0, 0)
        };
        // Bytes the memo kept from being copied in this refresh: of pages the
        // two kept alone would have had copied.
        #[cfg(feature = "diagnostics")]
        let mut memo_kept = 0usize;
        let (mut runs, mut run) = (Vec::new(), None::<(usize, bool)>);
        // Pages taken before and written since: in the order of their runs.
        let mut again_at: Vec<(usize, u64)> = Vec::new();
        let last = (to - 1) / PAGE;
        for page in from / PAGE..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let at = &mut copied[page - base];
            let taken = (*at).max(ranged);
            #[cfg(feature = "diagnostics")]
            if ranged > _kept && taken != 0 && write <= taken {
                let without = (*at).max(_kept);
                if without == 0 || write > without {
                    memo_kept += ((page + 1) * PAGE).min(to) - (page * PAGE).max(from);
                }
            }
            if taken == 0 || write > taken {
                // A page only partly in the range is copied in part: it
                // stays stale for the rest.
                let (start, end) = (self.start as usize, (self.start + self.len) as usize);
                if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
                    *at = now;
                }
                // Cut where pages taken before meet pages never taken.
                let again = taken != 0;
                if again {
                    again_at.push((page, taken));
                }
                if let Some((first, known)) = run
                    && known != again
                {
                    runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
                    run = None;
                }
                run.get_or_insert((page, again));
            } else if let Some((first, known)) = run.take() {
                runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
            }
        }
        // Cut to the range: next to it shaders may be writing the copy.
        if let Some((first, known)) = run {
            runs.push(((first * PAGE).max(from), ((last + 1) * PAGE).min(to), known));
        }
        // (`VICTORY_TAKE_LEAN`: no page taken again, no parts asked: the
        // runs are the same, `by_parts` of no pages.)
        let runs = if again_at.is_empty() && take_lean() {
            runs
        } else {
            let parts = crate::watch::parts_written(&again_at);
            // (Of guarded memory: what of it lay on pages written, the line of
            // `VICTORY_GUARD_PAGES`.)
            #[cfg(feature = "diagnostics")]
            if self.watched.load(Ordering::Relaxed) == GUARDED {
                crate::watch::guard_pages_taken(&again_at, &parts, from, to);
            }
            by_parts(runs, &again_at, &parts)
        };
        let bytes = self.take_all(runs);
        if crate::watch::light() {
            // All of the range is in the copy as of this asking: the last
            // range kept, the longest if it is, and in the memo
            // (`VICTORY_RANGE_MEMO`). (A range dropped is counted first: a
            // stamp asked from now on finds it moved.)
            let mut ranged = self.ranged.lock().unwrap_or_else(|e| e.into_inner());
            ranged.took(from, to, now, self.len, checks::stamps_armed(), &self.ranged_moved);
        }
        #[cfg(feature = "diagnostics")]
        ranges::kept_saved(memo_kept);
        bytes
    }

    /// [`Shadow::take`] of `runs` (from, to, known), on several threads if
    /// they are long: the big heap's copy has some 4 MB of them in each of
    /// 14 refreshes a frame, on one thread while the others had nothing.
    fn take_all(&self, runs: Vec<(usize, usize, bool)>) -> usize {
        const LONG: usize = 1 << 20;
        const PART: usize = 256 << 10;
        let bytes = runs.iter().map(|r| r.1 - r.0).sum();
        if bytes < LONG || !crate::watch::light() {
            for (from, to, known) in runs {
                self.take(from, to, known);
            }
            return bytes;
        }
        let mut parts = Vec::with_capacity(bytes / PART + runs.len());
        for (from, to, known) in runs {
            let mut at = from;
            while at < to {
                // Whole pages to a part.
                let next = ((at / PAGE) * PAGE + PART).min(to);
                parts.push((at, next, known));
                at = next;
            }
        }
        let this = std::ptr::from_ref(self) as usize;
        wide_each(parts.len(), move |i| {
            // SAFETY: `wide_each` returns when every part is done, before
            // the borrow of `self` ends. The parts lie apart.
            let this = unsafe { &*(this as *const Shadow) };
            let (from, to, known) = parts[i];
            this.take(from, to, known);
        });
        bytes
    }

    /// What shaders wrote in `[from, to)` (offsets) was put into title memory.
    fn note_landing(&self, from: usize, to: usize) {
        let first = self.start as usize / KERNEL_PAGE;
        let pages = (self.start as usize + from) / KERNEL_PAGE - first..(self.start as usize + to).div_ceil(KERNEL_PAGE) - first;
        let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
        if bits.is_empty() {
            let all = (self.start + self.len).div_ceil(KERNEL_PAGE as u64) as usize - first;
            bits.resize(all.div_ceil(64), 0);
        }
        for page in pages {
            bits[page / 64] |= 1 << (page % 64);
        }
        self.landing.store(true, Ordering::Release);
    }

    /// [`Shadow::take`] of `[from, to)`, which the copy held before and which
    /// is written since: where it may be only the landing that wrote it, the
    /// 4 KiB that title memory and the CPU's side have alike are left as they
    /// are, and nothing of them is sent ([`land_echo`]). With `all`, every
    /// page of it is looked at so ([`take_blocks`]).
    fn take_landed(&self, from: usize, to: usize, all: bool) -> usize {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let start = self.start as usize;
        self.card_fused_drop(from.saturating_sub(start), to.saturating_sub(start));
        let first = start / KERNEL_PAGE;
        // Runs of pages noted, and not noted (any more).
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        {
            let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
            let mut at = from;
            while at < to {
                let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                let page = at / KERNEL_PAGE - first;
                let landed = bits.get(page / 64).is_some_and(|word| word >> (page % 64) & 1 != 0);
                // (A page looked at in part is looked at again.)
                if landed && next - at == KERNEL_PAGE {
                    bits[page / 64] &= !(1 << (page % 64));
                }
                let noted = landed || all;
                match runs.last_mut() {
                    Some(last) if last.2 == noted && next - last.0 <= PAGE => last.1 = next,
                    _ => runs.push((at, next, noted)),
                }
                at = next;
            }
        }
        if let Some(side) = self.merging_now() {
            // The echo check and the copies on the card (`crate::host::merge`).
            for (from, to, noted) in runs {
                if noted {
                    side.push(from - start, to - start, crate::host::merge::Mode::Echo);
                    self.changed(from - start, to - start);
                } else {
                    self.copy(from, to);
                }
            }
            return to - from;
        }
        // (`VICTORY_TAKE_LEAN`: the runs that differed, noted for the card
        // once for the call, and the counters likewise.)
        let lean = take_lean();
        let mut differed: Vec<(usize, usize)> = Vec::new();
        let mut echoed = [0u64; 2];
        let mut echo = |same: bool, (a, b): (usize, usize)| {
            if !lean {
                ECHO[usize::from(!same)].fetch_add((b - a) as u64, Ordering::Relaxed);
                if !same {
                    self.changed(a, b);
                    self.card_changed(a, b);
                }
                return;
            }
            echoed[usize::from(!same)] += (b - a) as u64;
            if !same {
                self.changed(a, b);
                match differed.last_mut() {
                    Some(last) if last.1 == a => last.1 = b,
                    _ => differed.push((a, b)),
                }
            }
        };
        TITLE.with_borrow_mut(|title| {
            for (from, to, noted) in runs {
                if !noted {
                    self.copy(from, to);
                    continue;
                }
                // Whole pages in one pass where it can: each record of title
                // memory read once, compared with the CPU side's and put
                // over it where it differs ([`crate::safecopy::changed`]),
                // where the page was first read into a buffer and then
                // compared (list review RL-1). A page that is not whole, or
                // not there, goes the way below.
                let mut from = from;
                if echo_one_pass() && crate::safecopy::on() {
                    while from < to && from % KERNEL_PAGE == 0 && to - from >= KERNEL_PAGE {
                        let next = from + KERNEL_PAGE;
                        let mut bits = [0u64; KERNEL_PAGE / 32 / 64];
                        // SAFETY: inside the mapping of the copy's CPU side,
                        // which nothing else reads or writes there (as below);
                        // title memory is read by the fault-safe copy.
                        let there = unsafe {
                            crate::safecopy::changed(from as *const u8, self.data().add(from - start), KERNEL_PAGE / 32, &mut bits)
                        };
                        if !there {
                            break;
                        }
                        echo(bits.iter().all(|&b| b == 0), (from - start, next - start));
                        from = next;
                    }
                    if from >= to {
                        continue;
                    }
                }
                title.resize(to - from, 0);
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, to - from, false);
                let mut at = from;
                while at < to {
                    let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                    let title = &title[at - from..next - from];
                    // SAFETY: inside the mapping of the copy's CPU side, which
                    // nothing else reads or writes there: no shader's range
                    // holds it, and the parts of a refresh lie apart.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data().add(at - start), next - at) };
                    let same = title == held;
                    if !same {
                        held.copy_from_slice(title);
                    }
                    echo(same, (at - start, next - start));
                    at = next;
                }
            }
        });
        if lean {
            for (counter, n) in ECHO.iter().zip(echoed) {
                if n != 0 {
                    counter.fetch_add(n, Ordering::Relaxed);
                }
            }
            self.card_changed_runs(differed.into_iter());
        }
        to - from
    }

    /// Copies title memory `[from, to)` (inside the buffer) into the copy;
    /// `known`: the copy held it before ([`send_changed`]).
    fn take(&self, from: usize, to: usize, known: bool) -> usize {
        thread_local! {
            /// A page of title memory, as read.
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        if self.card.is_some() {
            crate::host::sends_copied();
        }
        let changes = self.changes_only.load(Ordering::Relaxed) || send_changed();
        if let Some(side) = self.merging_now() {
            // The card does what the lines below would (`crate::host::merge`).
            if !changes && known && self.landing.load(Ordering::Acquire) && land_echo() {
                return self.take_landed(from, to, false);
            }
            let start = self.start as usize;
            let whole = !changes || (!known && self.card.as_ref().is_some_and(|c| c.before.lock().unwrap_or_else(|e| e.into_inner()).is_none()));
            side.push(from - start, to - start, if whole { crate::host::merge::Mode::Whole } else { crate::host::merge::Mode::Changed });
            self.changed(from - start, to - start);
            return to - from;
        }
        let Some(card) = self.card.as_ref().filter(|_| changes) else {
            if known && self.card.is_some() && !crate::host::upcheck::on() {
                // (`VICTORY_TAKE_BLOCKS`: every page so, not only those a
                // landing was noted in.)
                let blocks = take_blocks();
                if blocks || (self.landing.load(Ordering::Acquire) && land_echo()) {
                    return self.take_landed(from, to, blocks);
                }
            }
            return self.copy(from, to);
        };
        let whole = !known && card.before.lock().unwrap_or_else(|e| e.into_inner()).is_none();
        let start = self.start as usize;
        let fused_update = shadow_fused_update();
        // (`VICTORY_TAKE_LEAN`: the runs for the card and the counters, once
        // for the call.)
        let lean = take_lean();
        let mut changed: Vec<(usize, usize)> = Vec::new();
        let mut sent = [0u64; 4];
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let mut at = from;
            while at < to {
                let n = (PAGE - at % PAGE).min(to - at);
                let title = &mut title[..n];
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), at as *const u8, n, false);
                // SAFETY: inside the mapping of the copy's CPU side, which
                // nothing else reads or writes there (the card copies from
                // it): no shader's range holds it, and the parts of a
                // refresh lie apart.
                let held = unsafe { std::slice::from_raw_parts_mut(self.data().add(at - start), n) };
                let was = crate::host::upcheck::on().then(|| held.to_vec());
                let runs = if whole || !fused_update {
                    let runs = if whole { vec![(0, n)] } else { dword_runs(at, held, title, 0) };
                    if !runs.is_empty() {
                        self.card_fused_drop(at - start, at - start + n);
                    }
                    for &(a, len) in &runs {
                        held[a..a + len].copy_from_slice(&title[a..a + len]);
                        self.changed(at - start + a, at - start + a + len);
                    }
                    runs
                } else {
                    // (The notes over the page go before its first byte is
                    // written, as above.)
                    let runs = word_runs_and_update(at, held, title, || self.card_fused_drop(at - start, at - start + n));
                    for &(a, len) in &runs {
                        self.changed(at - start + a, at - start + a + len);
                    }
                    runs
                };
                // (Not of a copy whose card side the CPU writes, [`rebar`]: its
                // runs mostly do not go up.)
                if !runs.is_empty() && crate::host::send_fused() && self.bar.is_null() {
                    self.card_fused_put(at - start, title, &runs);
                }
                if lean {
                    changed.extend(runs.iter().map(|&(a, len)| (at - start + a, at - start + a + len)));
                } else {
                    self.card_changed_runs(runs.iter().map(|&(a, len)| (at - start + a, at - start + a + len)));
                }
                if let Some(was) = was {
                    crate::host::upcheck::note(self.id, at - start, &was, held);
                }
                let counts: [u64; 4] =
                    [n as u64, if runs.is_empty() { n as u64 } else { 0 }, runs.iter().map(|r| r.1 as u64).sum::<u64>(), runs.len() as u64];
                if lean {
                    for (sum, n) in sent.iter_mut().zip(counts) {
                        *sum += n;
                    }
                } else {
                    SEND[0].fetch_add(counts[0], Ordering::Relaxed);
                    if runs.is_empty() {
                        SEND[1].fetch_add(counts[1], Ordering::Relaxed);
                    }
                    SEND[2].fetch_add(counts[2], Ordering::Relaxed);
                    SEND[3].fetch_add(counts[3], Ordering::Relaxed);
                }
                at += n;
            }
        });
        if lean {
            // In order and apart, as they would have come page by page.
            self.card_changed_runs(changed.into_iter());
            for (counter, n) in SEND.iter().zip(sent) {
                if n != 0 {
                    counter.fetch_add(n, Ordering::Relaxed);
                }
            }
        }
        to - from
    }

    /// Copies title memory `[from, to)`, cut to the buffer, into the copy.
    fn copy(&self, from: usize, to: usize) -> usize {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if let Some(side) = self.merging_now() {
            // Done by the card (`crate::host::merge`).
            if from < to {
                side.push(from - start, to - start, crate::host::merge::Mode::Whole);
                self.changed(from - start, to - start);
            }
            return to.saturating_sub(from);
        }
        // A thin copy: out of title memory into the sends' arena.
        if let Some(card) = self.card.as_ref().filter(|c| c.thin.load(Ordering::Acquire)) {
            let _side = card.side.read().unwrap_or_else(|e| e.into_inner());
            if card.thin.load(Ordering::Acquire) {
                if from < to {
                    self.copy_thin(card, from, to);
                }
                return to.saturating_sub(from);
            }
        }
        if self.card.is_some() {
            crate::host::sends_copied();
            self.card_fused_drop(from - start, to - start);
        }
        // SAFETY: inside the mapping (`from` and `to` are within the buffer).
        let at = unsafe { self.data().add(from - start) };
        if self.card.is_some() && from < to && crate::host::upcheck::on() {
            for_pieces_of(from - start, to - start, |a, b| {
                let was = self.card_held(a, b - a);
                // SAFETY: inside the mapping, as above.
                crate::host::copy_mapped(unsafe { self.data().add(a) }, (start + a) as *const u8, b - a, false);
                crate::host::upcheck::note(self.id, a, &was, &self.card_held(a, b - a));
            });
        } else {
            crate::host::copy_mapped(at, from as *const u8, to - from, false);
        }
        // After the bytes are in: a snapshot taken meanwhile is not current.
        self.changed(from - start, to - start);
        self.card_changed(from - start, to - start);
        to - from
    }

    /// Whether shaders read and write this copy in the card's own memory
    /// ([`cards`]).
    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    /// Shaders store in it what is not declared: from here on only the dwords
    /// the title changes go up ([`by_address`]).
    pub(crate) fn keep_stores(&self) {
        // (Its CPU side first: the dwords are compared with it. Left thin
        // for want of memory, it goes on sending the pages whole.)
        self.card_declared();
        if self.card_thin() {
            self.left_on_card.store(true, Ordering::Relaxed);
            return;
        }
        self.changes_only.store(true, Ordering::Relaxed);
    }

    /// Offsets `[from, to)` go up again whole, as the CPU's side has them.
    pub(crate) fn resend(&self, from: usize, to: usize) {
        self.card_changed(from, to);
    }

    /// The CPU side's bytes at offsets `[from, to)` changed: they go to the
    /// card's side before the next submission.
    fn card_changed(&self, from: usize, to: usize) {
        self.card_changed_runs(std::iter::once((from, to)));
    }

    /// Pages of the title's words under flights' writes, by mask, to go to
    /// the card's side with its changed runs ([`crate::masked`]).
    fn card_masked(&self, pages: Vec<crate::masked::Masked>) {
        let Some(card) = &self.card else {
            return;
        };
        if pages.is_empty() {
            return;
        }
        crate::masked::EVER.store(true, Ordering::Relaxed);
        crate::masked::MADE[0].fetch_add(pages.len() as u64, Ordering::Relaxed);
        crate::masked::MADE[1].fetch_add(pages.iter().map(|p| u64::from(p.count())).sum(), Ordering::Relaxed);
        let _dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        card.masks.lock().unwrap_or_else(|e| e.into_inner()).put(pages);
        // (Under the lock: what takes the list sees them or finds it set.)
        card.touch();
    }

    /// The masks [`card_dirty`] took for the send numbered `sent_as`
    /// ([`crate::masked`]; with the relay).
    pub(crate) fn card_masks_of(&self, sent_as: u64) -> Vec<crate::masked::Masked> {
        self.card.as_ref().map_or_else(Vec::new, |c| c.masks.lock().unwrap_or_else(|e| e.into_inner()).taken_as(sent_as))
    }

    /// With `VICTORY_SEND_FUSED` (`crate::host::send::fused`): the CPU
    /// side's offsets `[from, to)` are about to be written otherwise than by
    /// a refresh that notes them: the notes of the arena they overlap go.
    fn card_fused_drop(&self, from: usize, to: usize) {
        if from >= to || !crate::host::send_fused_ever() {
            return;
        }
        let Some(card) = &self.card else {
            return;
        };
        let mut fused = card.fused.lock().unwrap_or_else(|e| e.into_inner());
        // (In order and apart: their ends are in order too.)
        let gone: Vec<usize> = fused.range(..to).rev().take_while(|(_, v)| v.0 > from).map(|(&k, _)| k).collect();
        for k in gone {
            fused.remove(&k);
        }
    }

    /// Of [`Shadow::take`]: the runs (offset in `title`, bytes) it just put
    /// into the CPU side at offset `at` of the copy go into the sends' arena
    /// too, and are noted; those that go as pairs do not. The caller let go
    /// of the notes over the page first.
    fn card_fused_put(&self, at: usize, title: &[u8], runs: &[(usize, usize)]) {
        let Some(card) = &self.card else {
            return;
        };
        let runs: Vec<(usize, usize)> = runs.iter().copied().filter(|&(a, n)| !crate::host::goes_as_words(at + a, n)).collect();
        let bytes: u64 = runs.iter().map(|r| (r.1 as u64).next_multiple_of(16)).sum();
        if bytes == 0 {
            return;
        }
        let Some((generation, chunk, offset, to)) = crate::host::send_fused_room(bytes) else {
            return;
        };
        let mut notes = Vec::with_capacity(runs.len());
        let mut o = 0;
        for (a, n) in runs {
            // SAFETY: inside `title`, and inside the room the arena gave,
            // which is this call's alone (write-combined memory).
            unsafe {
                if crate::safecopy::stream() {
                    crate::safecopy::stream_copy(to.add(o), title.as_ptr().add(a), n);
                } else {
                    std::ptr::copy_nonoverlapping(title.as_ptr().add(a), to.add(o), n);
                }
            }
            notes.push((at + a, (at + a + n, generation, chunk, offset + o as u64)));
            o += n.next_multiple_of(16);
        }
        // The bytes out of this thread's buffers before they are noted.
        crate::safecopy::stream_fence();
        let mut fused = card.fused.lock().unwrap_or_else(|e| e.into_inner());
        fused.extend(notes);
    }

    /// Of `crate::host::send::take`, right after [`card_dirty`] took the
    /// copy's ranges: the notes of the arena's generation `generation`
    /// (from, to, memory, offset; in order), taken. (Every note is of bytes
    /// in the ranges just taken: a note is made with its ranges.)
    pub(crate) fn card_fused_of(&self, generation: u64) -> Vec<(usize, usize, u32, u64)> {
        let Some(card) = &self.card else {
            return Vec::new();
        };
        let taken = std::mem::take(&mut *card.fused.lock().unwrap_or_else(|e| e.into_inner()));
        taken.into_iter().filter(|(_, v)| v.1 == generation).map(|(k, v)| (k, v.0, v.2, v.3)).collect()
    }

    /// [`Shadow::card_changed`] of each of `runs`.
    fn card_changed_runs(&self, runs: impl Iterator<Item = (usize, usize)>) {
        let Some(card) = &self.card else {
            return;
        };
        let mut runs = runs.filter(|r| r.0 < r.1).peekable();
        if runs.peek().is_none() {
            return;
        }
        // With the card's side in card memory the CPU maps ([`rebar`]): written
        // there now, and nothing to go up, unless shaders write the copy.
        if !self.bar.is_null() {
            let runs: Vec<(usize, usize)> = runs.collect();
            if !self.rebar_through(&runs) {
                self.card_dirty_add(card, runs.into_iter());
            }
            return;
        }
        self.card_dirty_add(card, runs);
    }

    /// Of a copy whose card side lies in card memory the CPU maps
    /// ([`rebar`]): `runs` (offsets, in order and apart) of the CPU's side,
    /// just written from title memory, go straight into the card's side,
    /// while no shader was ever declared to write the copy and
    /// `VICTORY_REBAR_QUEUED` is off. Returns whether they did; if not, they
    /// go up by the queue as for any copy in the card's memory.
    fn rebar_through(&self, runs: &[(usize, usize)]) -> bool {
        if self.bar.is_null() || rebar::queued() {
            return false;
        }
        // (Set when a list that writes it is recorded, before its
        // submission's refreshes, or when a range shaders pick is declared,
        // after them: from then on every run keeps the queue's order with
        // the flights' writes. A declared range in the air says so too.)
        if self.written() || self.pending_any.load(Ordering::Acquire) {
            rebar::STATS[5].fetch_add(runs.len() as u64, Ordering::Relaxed);
            return false;
        }
        // SAFETY: the runs lie in the copy, whose two maps are each
        // `Card::size` bytes; the caller just wrote them on the CPU's side,
        // and the parts of a refresh lie apart.
        unsafe { rebar::through(self.data(), self.bar, runs) };
        true
    }

    /// `runs` (in order) of the CPU's side go up with the next submission.
    fn card_dirty_add(&self, card: &Card, runs: impl Iterator<Item = (usize, usize)>) {
        let mut runs = runs.peekable();
        if runs.peek().is_none() {
            return;
        }
        let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        for (from, to) in runs {
            match dirty.last_mut() {
                Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
                _ => dirty.push((from, to)),
            }
        }
        // (Under the lock: what takes the list sees it or finds it set.)
        card.touch();
    }

    /// Whether shaders were ever declared to write it.
    pub(crate) fn written(&self) -> bool {
        self.written.load(Ordering::Relaxed)
    }

    /// `bytes` were put into title memory at `address`, and the submission
    /// being prepared copies the same to the copy at that copy's place in its
    /// list: the reference (the CPU's side of a copy in the card's memory, the
    /// snapshot) takes them and nothing is sent. What the card makes of them
    /// is then what differs from them when the submission has run. The range
    /// is declared written by it, and its sends are taken.
    pub(crate) fn placed_copy(&self, address: usize, bytes: &[u8]) {
        let (from, to) = self.inside(address, bytes.len());
        if from >= to || self.place.is_some() {
            return;
        }
        let bytes = &bytes[self.start as usize + from - address..][..to - from];
        // A thin copy has no reference to take them. (Not met: a copy in a
        // list declares its bytes when it is recorded, which makes the side.)
        if self.card_thin() {
            self.changed(from, to);
            return;
        }
        crate::host::merge::copy_writing(self, from, to);
        let _merging = self.merging.write().unwrap_or_else(|e| e.into_inner());
        if self.card.is_some() {
            crate::host::sends_copied();
            self.card_fused_drop(from, to);
            // SAFETY: inside the mapping of the CPU's side, in a range no
            // refresh writes; the lock keeps the landing out.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data().add(from), bytes.len()) };
        } else if let Some(snapshot) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            // SAFETY: the snapshot's allocation holds the copy's length.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), snapshot.as_mut_ptr().add(from), bytes.len()) };
        }
        self.changed(from, to);
    }

    /// Of a copy in the card's memory: where its CPU side is (title memory
    /// itself while it is thin, [`card_thin_on`]: read it with the fault-safe
    /// copy then).
    pub(crate) fn card_data(&self) -> *const u8 {
        self.data()
    }

    /// Whether it is a thin copy in the card's memory, with no CPU side
    /// ([`card_thin_on`]). Read before [`Shadow::card_data`]: once this says
    /// no, that is the CPU side.
    pub(crate) fn card_thin(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.thin.load(Ordering::Acquire))
    }

    /// Shaders are declared to write the copy, by whatever way (a view of a
    /// dispatch, a range they pick, a copy in a list, the structure builder's
    /// stores). Of a copy in the card's memory: counted for the memory line,
    /// and a thin one gets its CPU side now ([`Shadow::card_side_made`]),
    /// before the sends of the submission whose shaders write are taken.
    pub(crate) fn card_declared(&self) {
        let Some(card) = &self.card else {
            return;
        };
        if card.declared.load(Ordering::Acquire) {
            return;
        }
        if card.thin.load(Ordering::Acquire) {
            self.card_side_made(card);
            if card.thin.load(Ordering::Acquire) {
                // No memory for its side: asked again at the next declaration.
                return;
            }
        }
        if !card.declared.swap(true, Ordering::AcqRel)
            && let Some(base) = card.counted
            && !card.thin.load(Ordering::Acquire)
        {
            CARD_SIDES[base].fetch_sub(card.size, Ordering::Relaxed);
            CARD_SIDES[base + 1].fetch_add(card.size, Ordering::Relaxed);
        }
    }

    /// Of a thin copy ([`card_thin_on`]): its CPU side is made and takes title
    /// memory as it is now, and all of the copy goes up with the next
    /// submission's sends, so that the card's side and the CPU's are the same
    /// bytes from then on, as for any copy. No refresh of the copy runs
    /// meanwhile (`Card::side`); a send already taking the copy reads title
    /// memory, the same bytes or newer, and what it takes goes up ahead of
    /// all of it.
    fn card_side_made(&self, card: &Card) {
        let _side = card.side.write().unwrap_or_else(|e| e.into_inner());
        if !card.thin.load(Ordering::Acquire) {
            return;
        }
        let made = host().and_then(|h| h.shared_buffer(card.size)).or_else(|| {
            // Memory let go the way a refused commit lets it go, then once more.
            crate::free_spare_memory();
            host().and_then(|h| h.shared_buffer(card.size))
        });
        let Some((staging, data)) = made else {
            // Left thin: no compare and no merge for it (the declarations
            // say so, [`Shadow::gpu_writes`]); what its shaders write stays on
            // the card, as for write-combined memory.
            tracing::warn!(
                start = format_args!("{:#x}", self.start),
                len = self.len,
                "a thin copy in the card's memory that shaders write got no CPU side for want of memory (VICTORY_CARD_THIN): \
                 what they write stays on the card and does not reach title memory"
            );
            return;
        };
        let what = if self.window { "title memory" } else { "title buffer" };
        crate::host::name(&staging, || format!("{what} {:#x}+{:#x}", self.start, self.len));
        // (Pages that are not there read as zeros, as in any copy.)
        crate::host::copy_mapped(data, self.start as *const u8, self.len as usize, false);
        // The side first, then the pointer, then the mark: what reads the
        // mark as cleared finds both.
        let _ = card.staging.set(staging);
        self.data.store(data, Ordering::Release);
        // The arena's notes hold title memory of an earlier moment: all of it
        // goes up out of the side instead. Marked before the mark is cleared:
        // a declaration that finds it cleared returns at once, and its
        // submission's sends must take all of it.
        self.card_fused_drop(0, self.len as usize);
        self.card_changed(0, self.len as usize);
        if let Some(base) = card.counted {
            CARD_SIDES[base + 2].fetch_sub(card.size, Ordering::Relaxed);
            CARD_SIDES[base].fetch_add(card.size, Ordering::Relaxed);
        }
        THIN[2].fetch_add(1, Ordering::Relaxed);
        card.thin.store(false, Ordering::Release);
    }

    /// Of a thin copy whose runs a submission's sends took and could not send
    /// (`crate::host::send::take` gave nothing: no memory for them, or its
    /// pass could not be made; what sends instead copies out of CPU sides):
    /// it gets its side now and all of it goes up with the next submission,
    /// and from then on it is sent as any copy. Returns whether it is still
    /// thin (no memory for a side either).
    pub(crate) fn card_thin_unsent(&self) -> bool {
        let Some(card) = self.card.as_ref().filter(|c| c.thin.load(Ordering::Acquire)) else {
            return false;
        };
        self.card_side_made(card);
        if card.thin.load(Ordering::Acquire) {
            // (Up again with the next submission, out of title memory.)
            self.card_changed(0, self.len as usize);
            return true;
        }
        false
    }

    /// [`Shadow::copy`] of a thin copy ([`card_thin_on`]), the caller holding
    /// `Card::side` shared: title memory `[from, to)` (inside the buffer)
    /// goes into the sends' arena, noted as a refresh's runs are
    /// ([`Shadow::card_fused_put`]), and up with the next submission.
    fn copy_thin(&self, card: &Card, from: usize, to: usize) {
        /// The most bytes of one note: the arena's memory is made by doubles
        /// of what is asked.
        const PIECE_MOST: usize = 4 << 20;
        let start = self.start as usize;
        self.card_fused_drop(from - start, to - start);
        // Every byte noted, a run that goes as words too: dirty runs join
        // their neighbours, and a run is taken from the arena only where
        // notes hold all of it.
        let mut notes = Vec::new();
        let mut at = from;
        while at < to {
            let n = PIECE_MOST.min(to - at);
            let Some((generation, chunk, offset, there)) = crate::host::send_fused_room(n as u64) else {
                break;
            };
            // (Pages that are not there read as zeros.)
            crate::host::copy_mapped(there, at as *const u8, n, false);
            notes.push((at - start, (at - start + n, generation, chunk, offset)));
            THIN[0].fetch_add(n as u64, Ordering::Relaxed);
            at += n;
        }
        if !notes.is_empty() {
            crate::safecopy::stream_fence();
            card.fused.lock().unwrap_or_else(|e| e.into_inner()).extend(notes);
        }
        self.changed(from - start, to - start);
        self.card_changed(from - start, to - start);
    }

    /// Of a copy in the card's memory whose title memory is opened for the
    /// card's merge: what it has for it (`crate::host::merge`).
    pub(crate) fn merge_side(&self) -> Option<&crate::host::merge::Side> {
        self.merge.as_deref()
    }

    /// [`Shadow::merge_side`], while refreshes hand their runs to the card.
    fn merging_now(&self) -> Option<&crate::host::merge::Side> {
        if ON_CPU.get() {
            return None;
        }
        self.merge.as_deref().filter(|side| side.active())
    }

    /// Offsets `[from, to)` handed to the card's merge with `mode` go the
    /// CPU's way after all, as the refresh that handed them would have done
    /// them (the merge was given up, or the title's bytes there are about to
    /// change before the pass could read them): title memory into the CPU's
    /// side, and up with the next send. The caller has waited for the passes
    /// in the air given a word of it.
    pub(crate) fn refresh_on_cpu(&self, from: usize, to: usize, mode: crate::host::merge::Mode) {
        use crate::host::merge::Mode;
        let (start, from, to) = (self.start as usize, from.min(self.len as usize), to.min(self.len as usize));
        if from >= to {
            return;
        }
        // (The send's copy engine and arena, as every writer of the CPU's
        // side: `crate::host::send`.)
        crate::host::sends_copied();
        self.card_fused_drop(from, to);
        ON_CPU.set(true);
        match mode {
            Mode::Whole => {
                self.copy(start + from, start + to);
            }
            Mode::Changed => {
                self.take(start + from, start + to, true);
            }
            Mode::Echo => {
                // `take_landed`'s look at a page noted landed: copied, 4 KiB
                // at a time, where title memory differs from the CPU's side.
                let mut title = vec![0u8; KERNEL_PAGE];
                let mut at = start + from;
                while at < start + to {
                    let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(start + to);
                    let title = &mut title[..next - at];
                    crate::host::copy_mapped(title.as_mut_ptr(), at as *const u8, next - at, false);
                    // SAFETY: inside the mapping of the copy's CPU side, which
                    // no pass of the card's writes there now (the caller's).
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data().add(at - start), next - at) };
                    if *title != *held {
                        held.copy_from_slice(title);
                        self.changed(at - start, next - start);
                        self.card_changed(at - start, next - start);
                    }
                    at = next;
                }
            }
        }
        ON_CPU.set(false);
    }

    /// With [`relay`]: offsets `ranges` (in order, joined) of the card's side
    /// and the CPU's side change on the card with send `sent_as` (the card's
    /// merge, `crate::host::merge`), as a send's would ([`card_dirty`]).
    pub(crate) fn card_sent_note(&self, sent_as: u64, ranges: &[(usize, usize)]) {
        let Some(card) = self.card.as_ref().filter(|_| relay()) else {
            return;
        };
        let _dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        let mut sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
        sent.forget(RELAY_FETCHED.load(Ordering::Acquire));
        sent.note_joined(sent_as, Arc::new(ranges.to_vec()));
    }

    /// Diagnostics: of a copy in the card's memory, what its CPU side holds
    /// at offsets `[at, at + len)` (cut to the copy).
    pub(crate) fn card_held(&self, at: usize, len: usize) -> Vec<u8> {
        let to = (at + len).min(self.len as usize);
        if self.card.is_none() || at >= to {
            return Vec::new();
        }
        if self.card_thin() {
            // Title memory, read the way that survives its pages going.
            let mut held = vec![0u8; to - at];
            crate::host::read_into((self.start as usize + at) as *const u8, &mut held);
            return held;
        }
        // SAFETY: inside the mapping; the caller holds the submission lock,
        // under which it is written but for what is being landed.
        unsafe { std::slice::from_raw_parts(self.data().add(at).cast_const(), to - at) }.to_vec()
    }

    /// Diagnostics: the offsets whose bytes have not gone to the card's side
    /// yet.
    pub(crate) fn card_dirty_now(&self) -> Vec<(usize, usize)> {
        self.card.as_ref().map_or_else(Vec::new, |c| c.dirty.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Of a copy in the card's memory: the CPU's side (PC memory), the
    /// card side's bytes from before if made yet, and their size.
    pub(crate) fn card_sides(&self) -> Option<(&ID3D12Resource, Option<ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // (None of a thin copy: no CPU side, and no shader writes it.)
        Some((card.staging.get()?, before, card.size))
    }

    /// Shader writes are declared for a copy in the card's memory: makes
    /// its "before" twin with `make` (bytes to buffer) if it has none.
    /// Whether one was made now: the caller fills it, whole, from the
    /// card's side before the submission's lists run. Without one (no
    /// memory) every piece of a declared range is fetched.
    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<ID3D12Resource>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        let mut before = card.before.lock().unwrap_or_else(|e| e.into_inner());
        if before.is_some() {
            return false;
        }
        *before = make(card.size);
        if before.is_some() {
            CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        }
        before.is_some()
    }

    /// The declared range `[address, end)` as the compare on the card
    /// takes it; `None` if none of it lies in the copy.
    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    /// [`Shadow::card_run`] of each of `each`, the next of the same pieces
    /// folded in ([`card_runs_folded_of`]).
    pub(crate) fn card_runs_folded(&self, each: impl Iterator<Item = (usize, usize)>) -> Vec<CardSpan> {
        card_runs_folded_of(self.start as usize, self.len as usize, each)
    }

    /// The pieces that hold offsets `[from, to)` of the copy (cut to it),
    /// as the card's hashing takes them.
    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    /// The offsets of piece `i` of `span` that lie in the span.
    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    /// The piece that holds offset `at`.
    pub(crate) fn card_piece_of(&self, at: usize) -> u32 {
        self.pieces(at, at + 1).start as u32
    }

    /// The offsets the compare on the card hashes of a piece: what lies of
    /// it in the card's buffer (which may be longer than the copy), widened
    /// to 16 bytes.
    pub(crate) fn card_hashed(&self, piece: u32) -> (usize, usize) {
        let size = self.card_hash_size() as usize;
        card_hashed_of(self.start as usize, size, piece as usize)
    }

    /// The bytes of the copy the card's hashes cover: the title buffer's own,
    /// rounded up to the hash's 16-byte step. The card's buffer is the title
    /// buffer rounded up to 64 KiB, of which a title buffer of 288 bytes can
    /// give nothing back but those (after fxceless c36971b2).
    /// `VICTORY_CARD_HASH_LEN=0`: the whole buffer.
    pub(crate) fn card_hash_size(&self) -> u64 {
        static OWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let size = self.card.as_ref().map_or(self.len, |c| c.size);
        if *OWN.get_or_init(|| std::env::var_os("VICTORY_CARD_HASH_LEN").is_none_or(|v| v != "0")) {
            self.len.next_multiple_of(16).min(size)
        } else {
            size
        }
    }

    /// The walls trace (`crate::host::walls_trace`): a piece of `fetched`
    /// bytes of this copy came back from the card and `written` of them
    /// went into title memory. Summed per buffer and logged once a frame:
    /// which shader-written buffers the title's CPU could see fresh in
    /// that frame, and how much of each changed.
    pub(crate) fn walls_merged(&self, fetched: usize, written: usize) {
        if !crate::host::walls_trace() {
            return;
        }
        static SEEN: Mutex<(u64, BTreeMap<u64, (u64, u32, u64, u64)>)> = Mutex::new((0, BTreeMap::new()));
        let frame = crate::frame::current();
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.0 != frame {
            let buffers: Vec<String> = seen
                .1
                .iter()
                .map(|(at, v)| format!("{at:#x}+{:#x}: {} pieces, {} fetched, {} written", v.0, v.1, v.2, v.3))
                .take(32)
                .collect();
            if !buffers.is_empty() {
                tracing::info!(
                    frame = seen.0,
                    count = seen.1.len(),
                    buffers = ?buffers,
                    "walls trace: shader-written card buffers merged into title memory in this frame"
                );
            }
            seen.1.clear();
            seen.0 = frame;
        }
        let entry = seen.1.entry(self.start).or_insert((self.len, 0, 0, 0));
        entry.1 += 1;
        entry.2 += fetched as u64;
        entry.3 += written as u64;
    }

    /// After a submission, for a copy in the card's memory: `gpu` is what
    /// the card's side holds at offset `at` on, in a piece the compare
    /// found differing. The bytes shaders wrote (those that differ from the
    /// CPU's side, which is what the card's side held when they started)
    /// go into title memory, from the first to the last of them, as
    /// [`Shadow::copy_back`] puts them; the CPU's side takes the result and
    /// sends it up before the next submission. `title` is scratch memory.
    /// Returns the bytes written to title memory.
    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        crate::host::merge::copy_writing(self, at, at + gpu.len());
        crate::host::sends_copied();
        self.card_fused_drop(at, at + gpu.len());
        // SAFETY: inside the mapping (checked above); only the submitting
        // thread writes it.
        let old = unsafe { std::slice::from_raw_parts_mut(self.data().add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        title.clear();
        title.resize(n, 0);
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            // The stretch as read: what the card did not change is the
            // title's, and may have been written again since.
            // As in `copy_back`: the card's byte where it is not what it
            // was before the submission, else the title's.
            let mut differs = 0u8;
            let was = title.clone();
            for ((t, g), o) in title.iter_mut().zip(gpu).zip(old.iter_mut()) {
                let wrote = if *g != *o { 0xffu8 } else { 0 };
                let merged = (*t & !wrote) | (*g & wrote);
                differs |= merged ^ *t;
                *t = merged;
                *o = merged;
            }
            if differs != 0 {
                written = put_changed(start + at, &was, title);
            }
        } else {
            // Title memory is not mapped there: the copy keeps what the
            // card wrote, as before.
            old.copy_from_slice(gpu);
        }
        // The card's side and its "before" take the result.
        self.card_changed(at, at + n);
        written
    }

    /// [`relay`], for a copy in the card's memory: `gpu` is what the
    /// card's side held at offset `at` on when a fetch sent after send
    /// `fetched_after` (`crate::host`'s order of the queue) ran, in a piece
    /// the compare found differing. The bytes that differ from the CPU's
    /// side are what shaders wrote; they go into title memory, from the
    /// first to the last of them, and into the CPU's side. Nothing is sent
    /// up afterwards (the card holds these bytes or newer ones: sending
    /// them up could undo a later flight's write), and the title's other
    /// bytes are left to the refresh.
    ///
    /// Left out: bytes of the CPU's side that hold title bytes the card
    /// had not received when the fetch ran, those still to go up and those
    /// that went up with a later send. There the card's side is the older
    /// one, and taking it for a shader's write would put it over what the
    /// title wrote. Under the CPU side's lock (the snapshot's, which such
    /// a copy has no other use for), as [`Shadow::merge_under_writes`].
    /// `title` is scratch memory. Returns the bytes written to title
    /// memory.
    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        crate::host::merge::copy_writing(self, at, at + gpu.len());
        crate::host::sends_copied();
        self.card_fused_drop(at, at + gpu.len());
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: inside the mapping (checked above). The offsets are in a
        // range declared and not done with, which no refresh writes; what
        // does write it (the title's bytes put in under shader writes)
        // holds the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(self.data().add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < at + n && b > at).collect();
            sent.near(fetched_after, at, at + n, &mut skip);
            // (And the words of masks, which are the title's.)
            card.masks.lock().unwrap_or_else(|e| e.into_inner()).near(fetched_after, at, at + n, &mut skip);
            skip
        };
        title.clear();
        title.resize(n, 0);
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        let was = title.clone();
        let mut changed = false;
        for (a, b) in outside(at, at + n, skip) {
            let (a, b) = (a - at, b - at);
            // Title memory that is not mapped: the CPU's side keeps what
            // the card wrote, as before; `title` is scratch then.
            changed |= merge_piece(&gpu[a..b], &mut held[a..b], &mut title[a..b]);
        }
        if !mapped || !changed {
            return 0;
        }
        put_changed(start + at, &was, title)
    }
}

/// For tests: copies with no host buffer behind them.
#[cfg(test)]
impl Shadow {
    /// A copy at `data` of title memory `[start, start + len)`, with a card
    /// side if `card`. It is never let go: there is no buffer to release.
    pub(crate) fn unbacked(start: u64, data: *mut u8, len: u64, card: bool) -> Arc<Shadow> {
        // SAFETY: an interface pointer nothing calls.
        let none = || unsafe { std::mem::transmute::<usize, ID3D12Resource>(8) };
        let mut shadow = Shadow::new(none(), data, 0, start, len);
        if card {
            shadow.card = Some(Card::new(Some(none()), len.next_multiple_of(PIECE as u64)));
        }
        let shadow = Arc::new(shadow);
        std::mem::forget(shadow.clone());
        shadow
    }

    /// What shaders wrote goes into title memory ([`put_changed`]).
    pub(crate) fn put(at: usize, title: &[u8], merged: &[u8]) {
        put_changed(at, title, merged);
    }

    /// What is to go up to the card, noted as sent with `number`, as
    /// [`card_dirty`] does; notes of sends up to `merged` go.
    pub(crate) fn send_up(&self, number: u64, merged: u64) -> Vec<(usize, usize)> {
        let card = self.card.as_ref().unwrap();
        let mut dirty = card.dirty.lock().unwrap();
        let ranges = std::mem::take(&mut *dirty);
        let mut sent = card.sent.lock().unwrap();
        sent.forget(merged);
        sent.note(number, ranges.clone());
        ranges
    }

    /// What is to go up to the card, taken.
    pub(crate) fn take_dirty(&self) -> Vec<(usize, usize)> {
        std::mem::take(&mut *self.card.as_ref().unwrap().dirty.lock().unwrap())
    }
}

impl Shadow {
    /// [`Shadow::card_merge_relay`] of several pieces, each within one
    /// 64 KiB block of title memory: from and to (offsets in the copy), and
    /// where the fetched bytes are. On any thread: several may land pieces
    /// of one copy, no two the same bytes. Returns the bytes put into title
    /// memory.
    ///
    /// What is left out is as there, asked once for all of them: the notes
    /// of bytes that went up (or are to go up) behind the fetch only move
    /// from `dirty` to `sent`, with a later number, and grow only by
    /// [`Shadow::merge_under_writes`], which the lock held here keeps out.
    ///
    /// # Safety
    /// The third of each piece is the address of its bytes, which stay as
    /// they are during the call.
    pub(crate) unsafe fn land_card(&self, pieces: &[(usize, usize, usize)], fetched_after: u64, notes: &mut crate::land::Notes) -> u64 {
        let Some(card) = &self.card else {
            return 0;
        };
        let (from, to) = pieces.iter().fold((usize::MAX, 0), |(a, b), p| (a.min(p.0), b.max(p.1)));
        crate::host::merge::copy_writing(self, from, to);
        crate::host::sends_copied();
        self.card_fused_drop(from, to);
        let waiting = std::time::Instant::now();
        let _merging = self.merging.read().unwrap_or_else(|e| e.into_inner());
        crate::land::spent(crate::land::stat::LOCK, waiting);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < to && b > from).collect();
            sent.near(fetched_after, from, to, &mut skip);
            // (And the words of masks, which are the title's.)
            card.masks.lock().unwrap_or_else(|e| e.into_inner()).near(fetched_after, from, to, &mut skip);
            skip
        };
        let mut put = 0;
        for &(lo, hi, now) in pieces {
            if lo >= hi || hi > self.len as usize {
                continue;
            }
            let near: Vec<(usize, usize)> = skip.iter().copied().filter(|&(a, b)| a < hi && b > lo).collect();
            let parts: Vec<(usize, usize)> = outside(lo, hi, near).into_iter().map(|(a, b)| (a - lo, b - lo)).collect();
            // SAFETY: inside the mapping (checked above), in a range
            // declared and not done with, which no refresh writes; the
            // title's bytes are kept out by the lock; the caller's.
            // Where title memory is not mapped the CPU's side keeps what
            // the card wrote, as before.
            let merged =
                unsafe { crate::land::piece(self.start as usize + lo, now as *const u8, self.data().add(lo), &parts, true, notes, self) };
            self.walls_merged(hi - lo, merged as usize);
            if merged > 0 {
                self.note_landing(lo, hi);
            }
            put += merged;
        }
        put
    }

    /// [`Shadow::relay_merge`] of a piece `[at, at + n)` (within one 64 KiB
    /// block of title memory) of a copy in the PC's memory; on any thread,
    /// as [`Shadow::land_card`]. The copy is read once and never written.
    /// Returns the bytes put into title memory.
    pub(crate) fn land_back(&self, at: usize, n: usize, notes: &mut crate::land::Notes) -> u64 {
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let waiting = std::time::Instant::now();
        let _merging = self.merging.read().unwrap_or_else(|e| e.into_inner());
        crate::land::spent(crate::land::stat::LOCK, waiting);
        // The snapshot's memory stays where it is until the range is done
        // with (`copy_back_done`), which comes after this.
        let Some(held) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(Vec::as_mut_ptr) else {
            return 0;
        };
        // SAFETY: inside the copy's mapping (checked above), which only the
        // card writes there, and inside the snapshot's allocation, which
        // holds the copy's length (`writing`): these offsets are in a range
        // declared and not done with, whose bytes it holds, and the lock
        // keeps out what else writes them. Title memory that is not there
        // is looked at again when the next flight that declared the range
        // lands.
        unsafe { crate::land::piece(self.start as usize + at, self.data().add(at), held.add(at), &[(0, n)], false, notes, self) }
    }

    /// What shaders wrote in 64 KiB block `block` (of title memory) of this
    /// copy was put into title memory beside the guard, which was noted as a
    /// write with number `now`, `before` the number of the block's last write
    /// before. If the copy held title memory's bytes of the block ahead of
    /// that it holds them still, and is noted to ([`crate::land`] says why);
    /// whether it was.
    ///
    /// That it did: it took the whole block after that write, and no other
    /// came that is not noted yet. Looked at after the note, whatever comes
    /// later has a number above it: a write of the title's takes the block's
    /// bit, until an asking has noted it.
    pub(crate) fn landed(&self, block: usize, before: u64, now: u64) -> bool {
        let Some(page) = block.checked_sub(self.start as usize / PAGE) else {
            return false;
        };
        let mut copied = self.copied.write().unwrap_or_else(|e| e.into_inner());
        let Some(at) = copied.get_mut(page) else {
            return false;
        };
        let held = *at != 0 && *at >= before && crate::watch::block_published(block);
        if held {
            *at = (*at).max(now);
        }
        held
    }
}

#[cfg(test)]
mod land_tests {
    use super::{Card, PIECE, Shadow};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// A copy in the card's memory of title memory at `title` (its card side
    /// is never looked at here), all bytes 0 on the CPU's side.
    fn copy_of(title: usize, len: usize) -> Option<Shadow> {
        let (buffer, data) = crate::host::host()?.shared_buffer(len as u64)?;
        // SAFETY: the mapping, `len` bytes.
        unsafe { std::ptr::write_bytes(data, 0, len) };
        let mut shadow = Shadow::new(buffer.clone(), data, 0, title as u64, len as u64);
        shadow.card = Some(Card::new(Some(buffer), len as u64));
        Some(shadow)
    }

    /// Memory that stays (`crate::watch` knows its addresses): private, or a
    /// view noted as the runtime notes the title's.
    fn memory(len: usize, view: bool) -> usize {
        use windows_sys::Win32::System::Memory as mem;
        // SAFETY: plain allocations of our own.
        unsafe {
            if !view {
                return mem::VirtualAlloc(std::ptr::null(), len, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as usize;
            }
            let section = mem::CreateFileMappingW(-1isize as _, std::ptr::null(), mem::PAGE_READWRITE, 0, len as u32, std::ptr::null());
            let at = mem::MapViewOfFile(section, mem::FILE_MAP_WRITE, 0, 0, len).Value as usize;
            crate::inplace::title_memory_section(section as usize, len as u64, true);
            crate::title_memory_remapped(at, len);
            crate::inplace::title_memory_view(at, len, section as usize, 0);
            at
        }
    }

    fn random(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 8) as usize
    }

    /// [`Shadow::land_card`] leaves title memory and the CPU's side as
    /// [`Shadow::card_merge_relay`] does, with title bytes that went up
    /// behind the fetch, or have not gone up, left out.
    #[test]
    fn pieces_land_as_the_merge_one_by_one_lands_them() {
        assert!(crate::safecopy::on());
        const LEN: usize = 3 * PIECE;
        let mut seed = 0x1234_5678_9abcu64;
        for view in [false, true] {
            let (a, b) = (memory(LEN, view), memory(LEN, view));
            let (Some(one), Some(many)) = (copy_of(a, LEN), copy_of(b, LEN)) else {
                return; // no host GPU
            };
            // SAFETY: the two memories and the two mappings.
            let bytes = |at: usize| unsafe { std::slice::from_raw_parts_mut(at as *mut u8, LEN) };
            for round in 0..40u32 {
                let base: Vec<u8> = (0..LEN).map(|_| random(&mut seed) as u8).collect();
                let (mut held, mut title, mut now) = (base.clone(), base.clone(), base);
                let (mut dirty, mut sent) = (Vec::new(), Vec::new());
                for k in 0..120 {
                    let at = random(&mut seed) % LEN / 4 * 4;
                    let n = (random(&mut seed) % 900 / 4 * 4).min(LEN - at);
                    match k % 4 {
                        0 | 1 => now[at..at + n].fill(random(&mut seed) as u8),
                        2 => title[at..at + n].fill(random(&mut seed) as u8),
                        // Title bytes put into the CPU's side meanwhile.
                        _ => {
                            let byte = random(&mut seed) as u8;
                            held[at..at + n].fill(byte);
                            title[at..at + n].fill(byte);
                            if k % 8 == 3 {
                                dirty.push((at, at + n));
                            } else {
                                sent.push((at, at + n, u64::from(round % 3) + (k as u64 / 16)));
                            }
                        }
                    }
                }
                let after = 4u64;
                for (shadow, at) in [(&one, a), (&many, b)] {
                    crate::watch::writing(at, LEN);
                    bytes(at).copy_from_slice(&title);
                    bytes(shadow.data() as usize).copy_from_slice(&held);
                    let card = shadow.card.as_ref().expect("made with one");
                    *card.dirty.lock().unwrap() = dirty.clone();
                    *card.sent.lock().unwrap() = super::SentRuns::of(&sent);
                }
                let pieces: Vec<(usize, usize)> = (0..3).map(|p| (p * PIECE + 16, (p + 1) * PIECE - 4)).collect();
                let mut scratch = Vec::new();
                for &(lo, hi) in &pieces {
                    one.card_merge_relay(lo, &now[lo..hi], after, &mut scratch);
                }
                let addressed: Vec<(usize, usize, usize)> =
                    pieces.iter().map(|&(lo, hi)| (lo, hi, now.as_ptr() as usize + lo)).collect();
                let mut notes = crate::land::Notes::default();
                // SAFETY: the fetched bytes are `now`'s.
                unsafe { many.land_card(&addressed, after, &mut notes) };
                notes.flush();
                assert!(bytes(a) == bytes(b), "title memory, round {round}");
                assert!(bytes(one.data() as usize) == bytes(many.data() as usize), "the CPU's side, round {round}");
            }
        }
    }

    /// Landings of one copy on several threads, the title writing dwords of
    /// the same blocks, and the title's bytes put into the CPU's side under
    /// the shaders' writes ([`Shadow::merge_under_writes`]), all at once. The
    /// card has never received the title's bytes: what is fetched holds older
    /// ones there, which must not be taken for shaders' writes.
    #[test]
    fn landings_and_title_bytes_going_in_keep_each_others_bytes() {
        assert!(crate::safecopy::on());
        const BLOCKS: usize = 16;
        const LEN: usize = BLOCKS * PIECE;
        let title = memory(LEN, true);
        let Some(shadow) = copy_of(title, LEN) else {
            return; // no host GPU
        };
        shadow.pending.lock().unwrap().push((title, title + LEN));
        shadow.pending_any.store(true, Ordering::Release);
        // SAFETY: committed, aligned; touched as atomics or by the landing's
        // stores of whole dwords.
        let dword = |i: usize| unsafe { &*((title + i * 4) as *const AtomicU32) };
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                let mut value = 1u32;
                while !stop.load(Ordering::Relaxed) {
                    for i in (1..LEN / 4).step_by(4 * 331) {
                        assert_eq!(dword(i).swap(value, Ordering::Relaxed), value - 1, "dword {i}: undone");
                    }
                    value += 1;
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                value - 1
            });
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let mut runs = usize::MAX;
                    assert!(!shadow.merge_under_writes(title, LEN, &mut runs));
                    // Sent up, as the preparing of a submission would: noted
                    // with a number behind the fetches'.
                    let card = shadow.card.as_ref().expect("made with one");
                    let mut dirty = card.dirty.lock().unwrap();
                    let mut sent = card.sent.lock().unwrap();
                    sent.note(9, std::mem::take(&mut *dirty));
                }
            });
            let mut now = vec![0u8; LEN];
            for round in 1..200u32 {
                for block in (0..BLOCKS).filter(|b| !(*b as u32 * 5 + round).is_multiple_of(3)) {
                    for i in (block * PIECE / 4 + 3..(block + 1) * PIECE / 4).step_by(4) {
                        now[i * 4..i * 4 + 4].copy_from_slice(&(round << 20 | i as u32).to_le_bytes());
                    }
                }
                let at = now.as_ptr() as usize;
                crate::land::each(BLOCKS, &|b| {
                    let mut notes = crate::land::Notes::default();
                    let (lo, hi) = (b * PIECE, (b + 1) * PIECE);
                    // SAFETY: the fetched bytes are `now`'s; each block once.
                    unsafe { shadow.land_card(&[(lo, hi, at + lo)], 8, &mut notes) };
                    notes.flush();
                });
                for i in (3..LEN / 4).step_by(4 * 53) {
                    let expect = u32::from_le_bytes(now[i * 4..i * 4 + 4].try_into().expect("four"));
                    assert_eq!(dword(i).load(Ordering::Relaxed), expect, "round {round} dword {i}");
                }
            }
            stop.store(true, Ordering::Relaxed);
            let last = writer.join().expect("nothing undone");
            assert!((1..LEN / 4).step_by(4 * 331).all(|i| dword(i).load(Ordering::Relaxed) == last));
        });
    }
}

struct Entry {
    end: u64,
    shadow: Option<Arc<Shadow>>,
    /// The title made it without unordered access ([`register_buffer`]).
    read_only: bool,
}

/// Title buffers by (start address, resource), with their copy once made.
///
/// Read by every view a draw names, on all recording threads at once, and
/// written when a buffer comes, goes or gets its copy: readers share it.
static BUFFERS: std::sync::RwLock<BTreeMap<(u64, usize), Entry>> = std::sync::RwLock::new(BTreeMap::new());

fn buffers() -> std::sync::RwLockWriteGuard<'static, BTreeMap<(u64, usize), Entry>> {
    buffers_at(0, u64::MAX)
}

/// [`buffers`], for a change of the entries that start in `[lo, hi)` alone
/// (an empty range: of none, only a copy made where there was none): what is
/// remembered of other entries stands with [`ring_on`] ([`memo::Ring`]).
fn buffers_at(lo: u64, hi: u64) -> std::sync::RwLockWriteGuard<'static, BTreeMap<(u64, usize), Entry>> {
    let map = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    // (Only who holds the lock moves the count.)
    RING.put(BUFFERS_CHANGED.load(Ordering::Relaxed) + 1, lo, hi);
    // What threads remember of it ([`FOUND`]) is of before.
    BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
    map
}

/// The last changes of [`BUFFERS`], by the starts they touched.
static RING: memo::Ring = memo::Ring::new();

/// Whether what a thread remembers of [`lookup`]'s answers stands through
/// changes of the buffers' map that cannot change them (`VICTORY_SHADOW_RING=1`;
/// off by default; with `VICTORY_AB` naming it, on and off while the title
/// runs): a buffer made, released or given its copy elsewhere. Without it
/// every such change anywhere makes every thread ask the map again for
/// everything ([`BUFFERS_CHANGED`]), and titles make and release buffers as
/// they draw. It holds for [`FOUND`] and, with [`memo_on`], for [`MEMO`].
///
/// Why the answers are the same: [`lookup`] walks the map down from the
/// ask's address and takes the first entry that reaches the ask's end. A
/// change at a start below the answer's (or, for a window, below the 64
/// entries the walk meets) is not met before the answer; one at a start
/// above the ask's address is not met at all. So an answer stands while the
/// changes since it (the last [`memo::KEPT`], each kept with the starts it
/// touched, [`buffers_at`]) touched no start between its floor and its end
/// ([`memo::Region::floor`]); older or unknown ones are asked again. A copy
/// made for an entry that had none changes no remembered answer: one was
/// only remembered of an entry with a copy, and an entry without one, met
/// first, would have been the answer. A copy taken out of entries
/// (`in_place_let_go`) counts as a change of every start below its end. The
/// proof by model: `memo::tests::a_region_that_stands_answers_as_the_walk`.
fn ring_on() -> bool {
    crate::asked!("VICTORY_SHADOW_RING")
}

/// How often [`BUFFERS`] was taken to be changed.
static BUFFERS_CHANGED: AtomicU64 = AtomicU64::new(1);

/// Answers a thread remembers.
const FOUND_MOST: usize = 1024;

/// An ask (address, bytes), the count of changes it was answered at, and the
/// answer, with the start of its entry (for [`ring_on`]).
type Found = (u64, u64, u64, std::sync::Weak<Shadow>, u64);

thread_local! {
    /// The last answers of [`lookup`] out of [`BUFFERS`], by a hash of the
    /// ask: the same buffers are asked about draw after draw, from five
    /// threads, each time through the map's lock and a dozen of its nodes
    /// (7 % of the recording threads' time, profile waits-1).
    static FOUND: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What [`lookup`] did, for the frame line ([`lookup_line`]): counted per
/// thread and added up every 256 lookups, by whose thread asked (the title's,
/// or one of ours, named `victory-*`). One lookup in 64 is timed, and counted
/// 64 times.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) mod lookups {
    /// Lookups; answered by [`super::MEMO`], by [`super::FOUND`], by the
    /// buffers' map (shared lock), outside buffers (the windows' map), under
    /// the buffers' writer lock; remembered answers found stale, kept through
    /// changes elsewhere ([`super::ring_on`]); nanoseconds (sampled).
    pub(crate) const ASKED: usize = 0;
    pub(crate) const MEMO_HIT: usize = 1;
    pub(crate) const QUICK_HIT: usize = 2;
    pub(crate) const MAP: usize = 3;
    pub(crate) const OUTSIDE: usize = 4;
    pub(crate) const WRITER: usize = 5;
    pub(crate) const STALE: usize = 6;
    pub(crate) const RING_KEPT: usize = 7;
    pub(crate) const NS: usize = 8;
    const KINDS: usize = 9;

    #[cfg(feature = "diagnostics")]
    static ALL: [[std::sync::atomic::AtomicU64; KINDS]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; KINDS] }; 2];

    #[cfg(feature = "diagnostics")]
    thread_local! {
        /// This thread's counts, and whether it is ours (0 not known yet, 1
        /// the title's, 2 ours).
        static HERE: std::cell::Cell<([u64; KINDS], u8)> = const { std::cell::Cell::new(([0; KINDS], 0)) };
    }

    /// Whether this thread is one of ours (`victory-*`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn ours() -> bool {
        std::thread::current().name().is_some_and(|name| name.starts_with("victory"))
    }

    #[cfg(feature = "diagnostics")]
    fn add(what: usize, n: u64) {
        HERE.with(|here| {
            let (mut counts, mut whose) = here.get();
            if whose == 0 {
                whose = if ours() { 2 } else { 1 };
            }
            counts[what] += n;
            if what == ASKED && counts[ASKED] % 256 == 0 {
                for (all, n) in ALL[usize::from(whose - 1)].iter().zip(&mut counts) {
                    all.fetch_add(std::mem::take(n), std::sync::atomic::Ordering::Relaxed);
                }
            }
            here.set((counts, whose));
        });
    }

    /// Counts one of what [`lookup`](super::lookup) did.
    #[inline]
    pub(crate) fn count(what: usize) {
        #[cfg(feature = "diagnostics")]
        add(what, 1);
        #[cfg(not(feature = "diagnostics"))]
        let _ = what;
    }

    /// One lookup, counted when dropped; timed if it is the 64th.
    #[cfg(feature = "diagnostics")]
    pub(crate) struct Timed(Option<std::time::Instant>);

    #[cfg(feature = "diagnostics")]
    impl Timed {
        pub(crate) fn start() -> Timed {
            let timed = HERE.with(|here| here.get().0[ASKED] % 64 == 63);
            Timed(timed.then(std::time::Instant::now))
        }
    }

    #[cfg(feature = "diagnostics")]
    impl Drop for Timed {
        fn drop(&mut self) {
            if let Some(began) = self.0 {
                add(NS, began.elapsed().as_nanos() as u64 * 64);
            }
            add(ASKED, 1);
        }
    }

    /// [`ALL`], taken: the title's threads', then ours.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn take() -> [[u64; KINDS]; 2] {
        std::array::from_fn(|t| std::array::from_fn(|i| ALL[t][i].swap(0, std::sync::atomic::Ordering::Relaxed)))
    }
}

/// The frame line of [`lookup`] ([`lookups`]): how often the title's threads
/// and ours look up host copies, how they were answered, and about how long
/// it took (`VICTORY_SHADOW_MEMO`, `VICTORY_SHADOW_RING`).
#[cfg(feature = "diagnostics")]
pub(crate) fn lookup_line(frames: f64) {
    use lookups::*;
    let [title, ours] = take().map(|n| n.map(|n| n as f64 / frames));
    let of = |n: &[f64; 9]| {
        format!(
            "{:.0} ({:.2} ms): {:.0} remembered by range, {:.0} by ask, {:.0} from the buffers' map, {:.0} outside buffers, {:.1} \
             under the writer's lock; {:.1} remembered found stale, {:.1} kept through changes elsewhere",
            n[ASKED],
            n[NS] / 1e6,
            n[MEMO_HIT],
            n[QUICK_HIT],
            n[MAP],
            n[OUTSIDE],
            n[WRITER],
            n[STALE],
            n[RING_KEPT],
        )
    };
    tracing::info!(
        "host copies looked up per frame: on the title's threads {}; on ours {} (VICTORY_SHADOW_MEMO is {}, VICTORY_SHADOW_RING {})",
        of(&title),
        of(&ours),
        if memo_on() { "on" } else { "off" },
        if ring_on() { "on" } else { "off" },
    );
    // (The memo of ranges taken whole, `VICTORY_RANGE_MEMO`: a line of its
    // own.)
    ranges::line(frames);
}

/// Whether [`FOUND`] is kept (`VICTORY_QUICK_FIND=0`: not).
fn quick_find() -> bool {
    crate::toggled!("VICTORY_QUICK_FIND")
}

fn found_at(address: u64, len: u64) -> usize {
    let h = (address ^ len.rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 54) as usize % FOUND_MOST
}

/// What this thread remembers of an ask, if nothing changed since (with
/// [`ring_on`]: nothing that could change it).
fn found(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let changed = BUFFERS_CHANGED.load(Ordering::SeqCst);
    let ring = ring_on();
    let shadow = FOUND.with(|f| {
        let mut f = f.borrow_mut();
        let (a, n, at, shadow, floor) = f.get_mut(found_at(address, len))?;
        if (*a, *n) != (address, len) {
            return None;
        }
        if *at != changed {
            // (The walk from `address` meets the starts from the answer's up.)
            if !(ring && RING.clear_of(*at, changed, *floor, address.saturating_add(1))) {
                lookups::count(lookups::STALE);
                return None;
            }
            lookups::count(lookups::RING_KEPT);
            *at = changed;
        }
        shadow.upgrade()
    })?;
    // Whoever takes the map to let a copy go that nobody holds finds it held
    // now, or had counted before: then it is not handed out.
    std::sync::atomic::fence(Ordering::SeqCst);
    (BUFFERS_CHANGED.load(Ordering::SeqCst) == changed).then_some(shadow)
}

/// Remembers an answer given while `changed` was the count, of the entry
/// that starts at `floor`.
fn remember(address: u64, len: u64, changed: u64, shadow: &Arc<Shadow>, floor: u64) {
    FOUND.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_empty() {
            f.resize_with(FOUND_MOST, || (0, 0, 0, std::sync::Weak::new(), 0));
        }
        f[found_at(address, len)] = (address, len, changed, Arc::downgrade(shadow), floor);
    });
}

fn buffers_read() -> std::sync::RwLockReadGuard<'static, BTreeMap<(u64, usize), Entry>> {
    BUFFERS.read().unwrap_or_else(|e| e.into_inner())
}

/// A title buffer exists at `start` (`len` bytes).
pub(crate) fn register(resource: usize, start: u64, len: u64) {
    register_buffer(resource, start, len, false);
}

/// [`register`], saying whether the title made the buffer without unordered
/// access (`read_only`: shaders do not write it through views of its own; a
/// title copy done on the card, or a writable buffer placed over it, still
/// may: [`rebar`]).
pub(crate) fn register_buffer(resource: usize, start: u64, len: u64, read_only: bool) {
    let before = buffers_at(start, start + 1).insert(
        (start, resource),
        Entry {
            end: start + len,
            shadow: None,
            read_only,
        },
    );
    // A buffer made again at the same place and address: its old copy may
    // still be named by lists and descriptors, as one the title released.
    if let Some(shadow) = before.and_then(|e| e.shadow) {
        crate::host::retire(shadow);
    }
}

/// The title released it; lists that still hold its copy keep it alive.
pub(crate) fn unregister(resource: usize, start: u64) {
    buffers_at(start, start + 1).remove(&(start, resource));
}

/// The title buffer holding `address`, as (start, length), without making
/// its copy (diagnostics: which buffer a dropped program's root view names).
#[cfg(feature = "diagnostics")]
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    // (Changes nothing.)
    buffers_at(u64::MAX, u64::MAX)
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end > address)
        .map(|(k, e)| (k.0, e.end - k.0))
}

/// Title memory `[at, at + len)` is about to show something else or be
/// given up: what is in place there (`crate::inplace`) is taken out of the
/// tables, so that the next ask makes a copy or opens the memory anew, and
/// goes when no list and no slot holds it any more. Returns how many.
pub(crate) fn in_place_let_go(at: u64, len: u64) -> u64 {
    let end = at.saturating_add(len);
    let mut gone: Vec<Arc<Shadow>> = Vec::new();
    {
        let mut map = loose_write();
        let keys: Vec<(u64, u64)> = map
            // (A window reaches back at most its cell, and with a reach
            // ([`reach`]) a cell more.)
            .range((at.saturating_sub(WINDOW + reach().next_multiple_of(WINDOW)), 0)..(end, 0))
            .filter(|(key, shadow)| shadow.place.is_some() && key.0 + key.1 > at)
            .map(|(key, _)| *key)
            .collect();
        let before = gone.len();
        gone.extend(keys.into_iter().filter_map(|key| map.remove(&key)));
        if gone.len() != before {
            LOOSE_MOVED.fetch_add(1, Ordering::SeqCst);
        }
    }
    {
        // As `lookup` finds a buffer: among the 256 that start below. (Any
        // start below the end may lose its copy.)
        let mut map = buffers_at(0, end);
        for (_, entry) in map.range_mut(..(end, 0)).rev().take(256) {
            if entry.end > at && entry.shadow.as_ref().is_some_and(|s| s.place.is_some()) {
                gone.extend(entry.shadow.take());
            }
        }
    }
    let n = gone.len() as u64;
    for shadow in gone {
        crate::host::retire(shadow);
    }
    n
}

/// For the in-place census (`crate::inplace`): the title buffers (start,
/// bytes, false) and the windows outside buffers that have a copy (start,
/// bytes, true).
pub(crate) fn spans() -> Vec<(u64, u64, bool)> {
    let mut spans: Vec<(u64, u64, bool)> = buffers_read().iter().map(|(key, entry)| (key.0, entry.end - key.0, false)).collect();
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    spans.extend(loose.keys().map(|&(start, len)| (start, len, true)));
    spans
}

/// The copy of the innermost title buffer holding `[address, address +
/// len)`, made on first use. A `len` of 0 or 1 is an ask without a length
/// (a root view: the caller reads on to the copy's end).
pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    lookup(address, len, false)
}

/// As [`find`], for an ask that is done with the copy when its list has
/// run (a draw's vertex and index buffers, indirect arguments): outside
/// buffer objects it takes a window that is there already and holds the
/// range ([`holder`]), and makes one of its own only if none does.
///
/// [`find`] names a window by the ask alone, which a descriptor slot needs
/// (the slot shows the window its view found when it was made, and the
/// pass that brings it up to date must find the same one). A draw needs no
/// such thing: it binds the copy it found and brings that copy up to date.
/// Named by the ask alone, every draw's range was a window of its own
/// wherever the windows are cut finer than 4 MiB: draws that bind
/// different ranges of the same memory then each copied their range, and
/// windows nothing asked for again for ten seconds were let go and made
/// (and copied) anew. Run 71, on a 256 KiB grid: 350 MB copied per frame
/// against 120 MB, 7,087 write-watch askings against 2,600, and 5,263
/// windows (4.5 GB) let go in two minutes against 393 in a whole run.
pub(crate) fn find_any(address: u64, len: u64) -> Option<Arc<Shadow>> {
    // With whole windows (the default) there is one window to a cell and
    // nothing to choose: exactly `find`.
    if !fine() {
        return find(address, len);
    }
    lookup(address, len, true)
}

/// The copy [`find`] gives for a range inside a title buffer, if it was made.
pub(crate) fn peek(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let end = address.checked_add(len.max(1))?;
    buffers_read().range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end).and_then(|(_, e)| e.shadow.clone())
}

/// Whether a thread remembers [`lookup`]'s answers by the range they serve
/// (`VICTORY_SHADOW_MEMO=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs): a buffer's copy for every ask inside the
/// buffer, a window's for every ask that names that window ([`MEMO`],
/// [`memo`]).
///
/// [`FOUND`] remembers an ask by its address and length, so an ask at
/// another address in the same buffer or window walks the map again: a
/// root view into a ring of constants advances with every draw, indirect
/// arguments walk their buffer record by record (`docs/bind-audit.md`), and
/// an ask outside buffers was never remembered at all: two locks, a walk of
/// 64 entries that finds nothing and a look in the windows' map, at every
/// root view of every draw there. Kelvaroq's 60 s sample across the title's
/// threads put shadow lookups at 131 ms a second (round 6 brief).
///
/// The answers are the same ([`memo`]'s module comment says why, and its
/// model test checks it). A window remembered is also forgotten when any
/// window is made or let go ([`LOOSE_CHANGED`]), and is noted as asked for
/// ([`note_window`]) as the windows' map would note it. With it,
/// `let_go_idle` looks for idle windows under the shared lock first, and
/// takes the writer's lock (and moves the count) only when it found one.
fn memo_on() -> bool {
    crate::asked!("VICTORY_SHADOW_MEMO")
}

thread_local! {
    /// The answers this thread remembers by range ([`memo_on`]).
    static MEMO: std::cell::RefCell<memo::Memo<Shadow>> = const { std::cell::RefCell::new(memo::Memo::new()) };
}

/// Whether an ask outside buffers is answered with the window it names
/// alone ([`window_of`]), not one chosen among those there ([`loose`]'s
/// `pick`): what [`MEMO`] keeps windows for.
fn named_alone(unsized_ask: bool, any: bool) -> bool {
    !(unsized_ask && tails()) && !(any && fine() && !unsized_ask)
}

/// The answer [`MEMO`] holds for `[address, end)`, if it stands.
fn remembered(address: u64, end: u64, unsized_ask: bool, named: Option<(u64, u64)>) -> Option<Arc<Shadow>> {
    let ring = ring_on().then_some(&RING);
    let (shadow, window) = MEMO.with_borrow_mut(|memo| {
        let region = memo.serving(address, end, named)?;
        let buffers = BUFFERS_CHANGED.load(Ordering::SeqCst);
        let windows = LOOSE_CHANGED.load(Ordering::SeqCst);
        if !memo::stands(region, buffers, windows, ring) {
            lookups::count(lookups::STALE);
            memo.forget(address, end, named);
            return None;
        }
        let kept = region.buffers != buffers;
        let window = region.window.is_some();
        let Some(shadow) = region.answer.upgrade() else {
            memo.forget(address, end, named);
            return None;
        };
        // As in [`found`]: who takes a map to let a copy go that nobody
        // holds finds it held now, or had counted before.
        std::sync::atomic::fence(Ordering::SeqCst);
        if BUFFERS_CHANGED.load(Ordering::SeqCst) != buffers || (window && LOOSE_CHANGED.load(Ordering::SeqCst) != windows) {
            return None;
        }
        if kept {
            lookups::count(lookups::RING_KEPT);
            region.buffers = buffers;
        }
        Some((shadow, window))
    })?;
    if window {
        note_window(&shadow, address, end, unsized_ask);
    }
    Some(shadow)
}

fn lookup(address: u64, len: u64, any: bool) -> Option<Arc<Shadow>> {
    #[cfg(feature = "diagnostics")]
    let _timed = lookups::Timed::start();
    let end = address.checked_add(len.max(1));
    let unsized_ask = len <= 1;
    let memo = memo_on();
    // (The window it would be outside buffers, where it names it alone.)
    let named = end
        .filter(|_| memo && named_alone(unsized_ask, any))
        .map(|end| if unsized_ask { unsized_window(address, reach()) } else { window_of(address, end, window()) });
    if memo
        && let Some(end) = end
        && let Some(shadow) = remembered(address, end, unsized_ask, named)
    {
        lookups::count(lookups::MEMO_HIT);
        return Some(shadow);
    }
    let quick = quick_find();
    if quick && let Some(shadow) = found(address, len) {
        lookups::count(lookups::QUICK_HIT);
        return Some(shadow);
    }
    let end = end?;
    {
        let map = buffers_read();
        match map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end) {
            // The copy is made already (nearly always).
            Some((key, Entry { shadow: Some(shadow), end: last, .. })) => {
                lookups::count(lookups::MAP);
                // (Nobody changes the map while this lock is held.)
                let changed = BUFFERS_CHANGED.load(Ordering::SeqCst);
                if quick {
                    remember(address, len, changed, shadow, key.0);
                }
                if memo && memo::no_nested(&map, *key, *last) {
                    MEMO.with_borrow_mut(|m| {
                        m.remember(memo::Region {
                            lo: key.0,
                            hi: *last,
                            window: None,
                            floor: key.0,
                            buffers: changed,
                            windows: 0,
                            answer: Arc::downgrade(shadow),
                        })
                    });
                }
                return Some(shadow.clone());
            }
            Some(_) => {}
            None => {
                lookups::count(lookups::OUTSIDE);
                // With [`memo_on`]: whether no ask in the window finds a
                // buffer, as the map is now.
                let clear = named.and_then(|w| {
                    memo::clear_below(&map, |e| e.end, w.0, w.0 + w.1).map(|floor| (w, floor, BUFFERS_CHANGED.load(Ordering::SeqCst)))
                });
                drop(map);
                let mut seen = (0, (0, 0));
                let shadow = loose(address, end, unsized_ask, any, &mut seen)?;
                if let Some((w, floor, buffers)) = clear
                    && seen.1 == w
                {
                    MEMO.with_borrow_mut(|m| {
                        m.remember(memo::Region {
                            lo: w.0,
                            hi: w.0 + w.1,
                            window: Some(w),
                            floor,
                            buffers,
                            windows: seen.0,
                            answer: Arc::downgrade(&shadow),
                        })
                    });
                }
                return Some(shadow);
            }
        }
    }
    lookups::count(lookups::WRITER);
    // (A copy made where there was none changes no answer remembered:
    // [`ring_on`].)
    let mut map = buffers_at(u64::MAX, u64::MAX);
    let key = map
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end >= end)
        .map(|(k, _)| *k);
    let Some(key) = key else {
        drop(map);
        return loose(address, end, len <= 1, any, &mut (0, (0, 0)));
    };
    let entry = map.get_mut(&key)?;
    if entry.shadow.is_none() {
        let len = entry.end - key.0;
        // Rounded up so that views ending in the buffer's last 256 bytes fit.
        // Shaders write some buffers (unordered access), so not upload memory.
        let size = len.next_multiple_of(1 << 16);
        // In place, if asked for and the memory can be opened
        // (`crate::inplace::place_for`): the buffer is the title's own
        // memory. Not the big ones `cards` puts in the card's memory: those
        // are read too often to stay in the PC's.
        let big = cards() && (size >= card_limits().0 || card_all());
        if !big && let Some(placed) = crate::inplace::place_for(key.0, len, false) {
            entry.shadow = Some(Arc::new(Shadow::placed(placed, key.0, len, false)));
            return entry.shadow.clone();
        }
        // Made without unordered access and below the size of copies in the
        // card's own memory: two sides, the card's in card memory the CPU
        // maps, if asked for and there is room ([`rebar`]).
        if entry.read_only
            && cards()
            && size < card_limits().0
            && let Some(shadow) = rebar_copy(key.0, len, size, false)
        {
            let shadow = Arc::new(shadow);
            card_joins(&shadow);
            entry.shadow = Some(shadow);
            return entry.shadow.clone();
        }
        // Thin ([`card_thin_on`]): the card's side alone, and title memory
        // for the CPU's.
        // (Asked once: a copy turned down is counted.)
        let asked = card_thin_buffers().then(|| card_for(size));
        let (buffer, data, card) = match asked {
            Some(Some(on_card)) => {
                crate::host::name(&on_card, || format!("title buffer {:#x}+{len:#x} on the card", key.0));
                tracing::info!(
                    start = format_args!("{:#x}", key.0),
                    len,
                    "a buffer's host copy is in the card's memory, with no CPU side while no shader writes it"
                );
                (on_card, key.0 as *mut u8, Some(Card::new(None, size)))
            }
            Some(None) => {
                let (buffer, data) = host()?.shared_buffer(size)?;
                crate::host::name(&buffer, || format!("title buffer {:#x}+{len:#x}", key.0));
                (buffer, data, None)
            }
            None => {
                let (buffer, data) = host()?.shared_buffer(size)?;
                crate::host::name(&buffer, || format!("title buffer {:#x}+{len:#x}", key.0));
                // A big one, with `cards`: shaders get a buffer in the card's own
                // memory, and the one just made is the CPU's side.
                match card_for(size) {
                    Some(on_card) => {
                        crate::host::name(&on_card, || format!("title buffer {:#x}+{len:#x} on the card", key.0));
                        tracing::info!(
                            start = format_args!("{:#x}", key.0),
                            len,
                            "a buffer's host copy is in the card's memory"
                        );
                        (on_card, data, Some(Card::new(Some(buffer), size)))
                    }
                    None => (buffer, data, None),
                }
            }
        };
        let card = card.map(|card| card.counted_at(0));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if len >= 16 << 20 {
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "large buffer copied to the host"
            );
        } else {
            tracing::debug!(
                start = format_args!("{:#x}", key.0),
                len,
                "buffer copied to the host"
            );
        }
        let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
        shadow.card = card;
        if shadow.card.is_some() {
            shadow.merge = crate::host::merge::side_for(key.0, len);
        }
        let shadow = Arc::new(shadow);
        if shadow.card.is_some() {
            card_joins(&shadow);
        }
        if shadow.merge.is_some() {
            crate::host::merge::joins(&shadow);
        }
        entry.shadow = Some(shadow);
    }
    entry.shadow.clone()
}

/// Titles also use memory outside any buffer object as GPU memory (
/// the title's interface vertices, from its own allocator). Such memory
/// gets copies of the aligned windows it touches.
/// A window nothing names any more is let go ([`let_go_idle`]).
/// shortcut: a window is 4 MiB however little of it is read (the memory
/// line says how much was ever asked for, and how much was ever copied);
/// [`window`] cuts the windows of asks that give a length on a finer grid.
const WINDOW: u64 = 4 << 20;

/// The grid the windows of asks with a length are cut on, in bytes: 4 MiB
/// unless `VICTORY_WINDOW_KB` names a smaller power of two (64 at least).
/// A window is the PC's memory, all of it, however little of it is read:
/// 803 windows held 3.3 GB in run 60's gameplay, and all that was ever
/// asked for in them lay within 1.6 GB. On a grid of 1 MiB or 256 KiB a
/// window ends nearer to what is read. An ask without a length keeps the
/// 4 MiB grid whatever is set: a root view reads from its address to its
/// window's end ([`reach`] past the cell), and mesh streams bound that way
/// reach megabytes.
/// shortcut: the default stays 4 MiB until a run with the memory line's
/// window counts has shown what the finer grids give; the same memory
/// asked for with different ranges then lies in more than one window.
///
/// Unset, on a PC with under 24 GB of memory ([`small_ram_windows`]): 64 KiB,
/// with tails.
fn window() -> u64 {
    static GRID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *GRID.get_or_init(|| {
        let kb = std::env::var("VICTORY_WINDOW_KB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        grid(kb.or_else(|| small_ram_windows().then_some(64)))
    })
}

/// Whether windows are cut finer by default (`VICTORY_WINDOW_KB` 64 and
/// `VICTORY_WINDOW_TAILS` on unless set): on a PC with under 24 GB of
/// memory, the line `play-nvidia.ps1` draws for 16 GB PCs. There the memory
/// the card shares, half the PC's, is what runs out, and windows are most
/// of it: VIctory-Lite (didgori-1121, after the addendum to the research
/// report on trustno1-coder/VIctory-NVIDIA) went from 4.79 to 4.08 GB of
/// shared memory at 64 KiB with tails against 512 KiB, slot windows 2.33 to
/// 1.66 GB, at the same frame rate and 53 minutes of open world without a
/// crash (its 512 KiB grid lost the device after 10-13). On 32 GB the
/// finer grids saved nothing here (1 MiB with tails: 3,003 MB against
/// 3,032 MB), so they stay off there. Windows are never written by shaders,
/// and each list brings up to date the copy it bound, so more than one
/// copy of the same memory stays right ([`tails`]).
/// `VICTORY_SMALL_RAM_WINDOWS=0` or `1` decides instead.
fn small_ram_windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = match std::env::var("VICTORY_SMALL_RAM_WINDOWS").as_deref().map(str::trim) {
            Ok("1") => true,
            Ok("0") => false,
            _ => crate::host::total_physical_ram().is_some_and(|total| total < 24 << 30),
        };
        if on {
            tracing::info!("windows of title memory on a 64 KiB grid with tails (under 24 GB of memory; VICTORY_SMALL_RAM_WINDOWS=0: not)");
        }
        on
    })
}

/// The window grid in bytes for a setting in KiB: a power of two from
/// 64 KiB to 4 MiB, 4 MiB for anything else.
fn grid(kb: Option<u64>) -> u64 {
    match kb {
        Some(kb) if kb.is_power_of_two() && (64..=4096).contains(&kb) => kb << 10,
        _ => WINDOW,
    }
}

/// The window (start, bytes) of title memory for an ask of `[address,
/// end)` on a grid of `grid` bytes.
fn window_of(address: u64, end: u64, grid: u64) -> (u64, u64) {
    let start = address & !(grid - 1);
    (start, end.next_multiple_of(grid) - start)
}

/// What an ask without a length can read past the end of its 4 MiB cell, in
/// bytes: `VICTORY_WINDOW_REACH_KB` (a multiple of 64, 4096 at the most; read
/// once; unset or 0: nothing, as before). After CristianCiubancan (2 MiB
/// there by default; off here until measured).
///
/// A root view has no length: the console reads from its address as far as
/// the program goes. The title binds each mesh's vertex block that way, and
/// the block's streams lie megabytes apart (positions, then normals, texture
/// coordinates, part numbers). A window that ends with the cell cuts off
/// every block that begins near the cell's end, and what lies past it reads
/// zeros: vehicle bodies with panels missing or drawn as slabs across the
/// body, matte paint, decals missing from part of the body. (Upstream, one
/// captured frame: 3,613 such views, 4 with a stream that began past its
/// window; a van's block of 1.1 MB began 128 KiB below the line.)
/// shortcut: a block longer than the reach that begins nearer than its
/// length to the line is still cut off (the longest stream offset seen
/// upstream is 2.4 MB). Every window of such asks is the reach longer: more
/// of the PC's memory.
fn reach() -> u64 {
    static REACH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *REACH.get_or_init(|| {
        let asked = std::env::var("VICTORY_WINDOW_REACH_KB").ok();
        let reach = reach_of(asked.as_deref().and_then(|v| v.trim().parse::<u64>().ok()));
        if reach > 0 {
            tracing::info!(
                kib = reach >> 10,
                "an ask without a length reads past its 4 MiB cell (VICTORY_WINDOW_REACH_KB)"
            );
        } else if asked.as_deref().is_some_and(|v| v.trim() != "0") {
            tracing::warn!(asked = ?asked, "VICTORY_WINDOW_REACH_KB takes a multiple of 64 up to 4096: no reach");
        }
        reach
    })
}

/// The reach in bytes for a setting in KiB: a multiple of 64 KiB up to
/// 4 MiB, nothing for anything else.
fn reach_of(kb: Option<u64>) -> u64 {
    match kb {
        Some(kb) if kb.is_multiple_of(64) && kb <= 4096 => kb << 10,
        _ => 0,
    }
}

/// The window (start, bytes) of an ask without a length at `address`: its
/// 4 MiB cell and `reach` bytes of the next ([`reach`]).
fn unsized_window(address: u64, reach: u64) -> (u64, u64) {
    (address & !(WINDOW - 1), WINDOW + reach)
}

/// Whether the window of an ask without a length begins at the ask instead
/// of at the 4 MiB line below it. Such an ask (a root view) reads from its
/// address to the end of its 4 MiB cell (and [`reach`] on); what lies below the lowest
/// address ever asked for in the cell is memory the host zeroed and nothing
/// reads (513 of run 65's 782 windows were asked for that way, 2,052 MB;
/// of all windows' 3,236 MB, 1,988 MB were ever copied). With this on, the
/// window is the cell's tail from the ask's step on ([`TAIL_STEP`]); an ask
/// lower in the cell later makes a longer tail, which every ask from then
/// on takes, and the shorter one goes when nothing holds it any more.
/// shortcut: off unless `VICTORY_WINDOW_TAILS=1` (or on a PC with under 24 GB,
/// [`small_ram_windows`]). A longer tail is another
/// host buffer than the shorter one: what was bound to the shorter stays
/// right only because every list brings up to date the copy it bound
/// (`draw.rs` keeps a root view's copy with its slot). It pays only
/// together with `VICTORY_WINDOW_KB` below 4096: on the 4 MiB grid an ask
/// with a length in the same cell makes the whole cell's window, and the
/// tail is that.
fn tails() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_WINDOW_TAILS").as_deref().map(str::trim) {
        Ok("1") => true,
        Ok(_) => false,
        // Unset: with the finer grid on small PCs ([`small_ram_windows`]).
        Err(_) => small_ram_windows() && std::env::var_os("VICTORY_WINDOW_KB").is_none(),
    })
}

/// Tails begin on multiples of this. A longer tail is a new host buffer,
/// filled from title memory from its first byte to its last: begun on the
/// 64 KiB page of each ask, a cell whose asks came from the top down made
/// up to 63 of them, one after the other (part of run 71's copies). On
/// this step it is 15 at most, and a tail holds up to 192 KiB it did not
/// need.
const TAIL_STEP: u64 = 256 << 10;

/// The window (start, bytes) a tail ask at `address` makes: from the ask's
/// step ([`TAIL_STEP`]) to the end of its 4 MiB cell and `reach` bytes on
/// ([`reach`]).
fn tail_of(address: u64, end: u64, reach: u64) -> (u64, u64) {
    let (cell, len) = window_of(address, end, WINDOW);
    let start = address & !(TAIL_STEP - 1);
    (start, cell + len + reach - start)
}

/// Of `windows` (start, bytes), the one an ask of `[address, end)` that
/// may take any window takes ([`find_any`]): the longest that holds the
/// whole range.
fn holder(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64) -> Option<(u64, u64)> {
    windows
        .filter(|&(start, bytes)| start <= address && start + bytes >= end)
        .max_by_key(|&(start, bytes)| (bytes, std::cmp::Reverse(start)))
}

/// Whether windows may be smaller than their 4 MiB cell (a finer grid, or
/// tails): only then is there more than one window to choose from.
fn fine() -> bool {
    tails() || window() < WINDOW
}

/// For the memory line: the bytes of title memory the windows alive lie
/// over (each byte once), beside the windows' own bytes in
/// [`memory`]: the difference is memory that is in more than one window,
/// which is copied once for each.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    cover(loose.keys().copied())
}

/// The bytes `windows` (start, bytes; in order of start) lie over, each
/// byte once.
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

/// Of `windows` (start, bytes; in order), the longest tail a tail ask at
/// `address` can take: the first that begins in the ask's cell at or below
/// the ask's page and ends where the cell ends (and `reach` bytes on).
fn longest_tail(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64, reach: u64) -> Option<(u64, u64)> {
    let (cell, len) = window_of(address, end, WINDOW);
    let step = address & !(TAIL_STEP - 1);
    windows
        .filter(|&(start, bytes)| start >= cell && start <= step && start + bytes == cell + len + reach)
        .min()
}

/// Whether `[address, address + len)` lies in one title buffer.
pub(crate) fn in_buffer(address: u64, len: u64) -> Option<(u64, u64)> {
    let end = address.checked_add(len)?;
    let map = buffers_read();
    let found = map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end);
    found.map(|(k, e)| (k.0, e.end - k.0))
}

/// Whether a title buffer of at most `most` bytes lies in `[address, address
/// + len)`, all of it or in part.
pub(crate) fn small_buffer_in(address: u64, len: u64, most: u64) -> bool {
    let map = buffers_read();
    map.range((address.saturating_sub(most), 0)..(address + len, 0))
        .any(|(key, entry)| entry.end > address && entry.end - key.0 <= most)
}

/// A copy of the memory `[start, start + len)` (an arena of
/// [`crate::memory`]'s, its directory, title memory around a small buffer)
/// for the programs that find memory by address, on the card: the structures
/// rays are traced through, read with every step of every ray.
///
/// What shaders write there by address is not brought back, so the copy is
/// the only place that has it. The CPU's side holds the bytes as they were
/// last taken, and only dwords that changed since go up.
pub(crate) fn by_address(start: u64, len: u64) -> Option<Arc<Shadow>> {
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    // At most so much on the card's own memory (4 GiB unless
    // `VICTORY_MEMORY_CARD_MB` says otherwise), and while it has room; past
    // that the side shaders see is in the PC's memory.
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static USED: AtomicU64 = AtomicU64::new(0);
    let most = *MOST.get_or_init(|| {
        let mb = std::env::var("VICTORY_MEMORY_CARD_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        mb.unwrap_or(4096) << 20
    });
    let room = host.video_memory().is_none_or(|[budget, used, ..]| used + len < budget / 100 * 97);
    let (staging, data) = host.shared_buffer(len)?;
    // What is counted and then not placed on the card (past the most, or
    // the card refused the buffer) is given back, or the count would grow
    // with every such call and keep later ones that fit off the card.
    let on_card = if room && USED.fetch_add(len, Ordering::Relaxed) + len <= most {
        host.uav_buffer(len).or_else(|| {
            USED.fetch_sub(len, Ordering::Relaxed);
            None
        })
    } else {
        if room {
            USED.fetch_sub(len, Ordering::Relaxed);
        }
        None
    };
    let buffer = match on_card {
        Some(buffer) => buffer,
        None => host.shared_buffer(len)?.0,
    };
    crate::host::name(&staging, || format!("title memory {start:#x}+{len:#x} by address, the CPU's side"));
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} by address"));
    // (Counted down with the windows' on the card when it goes.)
    WINDOW_CARD_BYTES.fetch_add(len, Ordering::Relaxed);
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.changes_only.store(true, Ordering::Relaxed);
    shadow.card = Some(Card::new(Some(staging), len));
    let shadow = Arc::new(shadow);
    card_joins(&shadow);
    Some(shadow)
}

/// Copies of title memory outside buffers, by (start, length).
static LOOSE: std::sync::RwLock<BTreeMap<(u64, u64), Arc<Shadow>>> = std::sync::RwLock::new(BTreeMap::new());

/// How often [`LOOSE`] was taken to be changed: what threads remember of
/// windows ([`MEMO`]) is of before.
static LOOSE_CHANGED: AtomicU64 = AtomicU64::new(1);

/// [`LOOSE`] taken to be changed.
fn loose_write() -> std::sync::RwLockWriteGuard<'static, BTreeMap<(u64, u64), Arc<Shadow>>> {
    let map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
    map
}

/// A window is handed out for an ask of `[address, end)`: when it was used
/// last, and what was asked of it.
fn note_window(shadow: &Shadow, address: u64, end: u64, unsized_ask: bool) {
    // (Read first: the lines are shared by all recording threads.)
    let now = crate::host::moment();
    if shadow.used.load(Ordering::Relaxed) != now {
        shadow.used.store(now, Ordering::Relaxed);
    }
    if shadow.asked[0].load(Ordering::Relaxed) > address {
        shadow.asked[0].fetch_min(address, Ordering::Relaxed);
    }
    if shadow.asked[1].load(Ordering::Relaxed) < end {
        shadow.asked[1].fetch_max(end, Ordering::Relaxed);
    }
    if unsized_ask {
        shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Counted up, under [`LOOSE`]'s writer's lock, whenever a window is put in
/// it or taken out ([`views_moved`]).
static LOOSE_MOVED: AtomicU64 = AtomicU64::new(0);

/// Counted up, under [`EXACT`]'s lock, whenever copies are taken out of it
/// ([`views_moved`]).
static EXACT_GONE: AtomicU64 = AtomicU64::new(0);

/// A count that moves whenever the copy [`find`] gives for some range, or
/// the copy of a view's own bytes [`exact`] gives, may have changed: a
/// buffer registered, released, given its copy or let go ([`BUFFERS`]), a
/// window of memory outside buffers made or let go ([`LOOSE`]), copies of
/// views' own bytes let go ([`EXACT`]). Each is counted while the table's
/// writer's lock is held, so whoever reads the count and then looks a copy
/// up finds what the table held at the count or later. A copy found for a
/// range while the count stays the same is the one found now
/// (`descriptor/host.rs` `view_stamps`). Copies of views' own bytes put in
/// [`EXACT`] change no answer given before (each is the answer for its own
/// range alone, and was none before).
pub(crate) fn views_moved() -> u64 {
    // (Each only grows: the sum is the same only if each is.)
    BUFFERS_CHANGED.load(Ordering::SeqCst) + LOOSE_MOVED.load(Ordering::SeqCst) + EXACT_GONE.load(Ordering::SeqCst)
}

/// The window for an ask of `[address, end)` outside buffers, made if it is
/// not there; `seen` gets the count of [`LOOSE_CHANGED`] the answer was
/// found at and its key.
fn loose(address: u64, end: u64, unsized_ask: bool, any: bool, seen: &mut (u64, (u64, u64))) -> Option<Arc<Shadow>> {
    let (cell, _) = window_of(address, end, WINDOW);
    let named = if unsized_ask { unsized_window(address, reach()) } else { window_of(address, end, window()) };
    // Under the lock, with the handing out: see `let_go_idle`.
    let note = |shadow: &Shadow| note_window(shadow, address, end, unsized_ask);
    // The window that serves the ask, by what `map` holds: the same choice
    // under the shared lock and under the writer's.
    let pick = |map: &BTreeMap<(u64, u64), Arc<Shadow>>| {
        if unsized_ask && tails() {
            let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
            longest_tail(there, address, end, reach()).unwrap_or_else(|| tail_of(address, end, reach()))
        } else if any && fine() && !unsized_ask {
            // The windows that begin in the ask's cell at or below the ask
            // (one that begins in a cell below and reaches this far is
            // passed over: the ask then makes its own).
            let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
            holder(there, address, end).unwrap_or(named)
        } else {
            named
        }
    };
    // The window is there already (nearly always): readers share the lock.
    // With tails or a finer grid every ask took the writer's lock before,
    // and the recording threads took turns at it (zys, ZigZagBoi1:
    // 107 ms of waits a recording there; ported by hand).
    {
        let map = making::read(&LOOSE);
        let key = pick(&map);
        if let Some(shadow) = map.get(&key) {
            note(shadow);
            *seen = (LOOSE_CHANGED.load(Ordering::SeqCst), key);
            return Some(shadow.clone());
        }
    }
    if making::outside() {
        return loose_outside(&pick, &note, seen);
    }
    let mut map = loose_write_waited();
    let (start, len) = pick(&map);
    // (What this answers, with what it may insert: no other change comes
    // while the lock is held.)
    *seen = (LOOSE_CHANGED.load(Ordering::SeqCst), (start, len));
    if let Some(shadow) = map.get(&(start, len)) {
        note(shadow);
        return Some(shadow.clone());
    }
    // (Counted for a root view's stream that asked for it: `streams::line`.)
    #[cfg(feature = "diagnostics")]
    streams::made(len);
    // In place, if asked for and the window's memory can be opened: the
    // window is the title's own memory, with nothing to copy.
    if let Some(placed) = crate::inplace::place_for(start, len, true) {
        let shadow = Arc::new(Shadow::placed(placed, start, len, true));
        note(&shadow);
        map.insert((start, len), shadow.clone());
        LOOSE_MOVED.fetch_add(1, Ordering::SeqCst);
        return Some(shadow);
    }
    let shadow = making::made(true, || made_window(start, len))?;
    note(&shadow);
    map.insert((start, len), shadow.clone());
    LOOSE_MOVED.fetch_add(1, Ordering::SeqCst);
    Some(shadow)
}

/// [`LOOSE`] taken to be changed by an ask ([`loose`]), its wait counted
/// ([`making::write`]).
fn loose_write_waited() -> std::sync::RwLockWriteGuard<'static, BTreeMap<(u64, u64), Arc<Shadow>>> {
    let map = making::write(&LOOSE);
    LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
    map
}

/// [`loose`] for a window that is not there, with
/// `VICTORY_WINDOWS_OUTSIDE_LOCK` ([`making::outside`]): made one at a time
/// ([`making::making`]) but outside [`LOOSE`]'s writer's lock, which is taken
/// only to put it in, so that asks for windows that are there go on
/// meanwhile. `pick` and `note` are [`loose`]'s.
///
/// The same window as under the writer's lock: only [`loose`] puts windows
/// in, and with the switch it does so holding [`making::making`] from the
/// look to the putting in, so the window `pick` chose is still the one to
/// make (windows let go meanwhile were not the one chosen, which was not
/// there). A window in place is made under the writer's lock as before:
/// `in_place_let_go` takes such windows out under it when their memory is
/// given up. One made meanwhile by an ask that took the writer's lock (the
/// switch flipped by `VICTORY_AB`) is taken, and the one made here let go.
#[allow(clippy::type_complexity)]
fn loose_outside(
    pick: &dyn Fn(&BTreeMap<(u64, u64), Arc<Shadow>>) -> (u64, u64),
    note: &dyn Fn(&Shadow),
    seen: &mut (u64, (u64, u64)),
) -> Option<Arc<Shadow>> {
    let _making = making::making();
    // Made by another ask while this one waited for its turn?
    let key = {
        let map = making::read(&LOOSE);
        let key = pick(&map);
        if let Some(shadow) = map.get(&key) {
            note(shadow);
            *seen = (LOOSE_CHANGED.load(Ordering::SeqCst), key);
            return Some(shadow.clone());
        }
        key
    };
    let (start, len) = key;
    // (Counted for a root view's stream that asked for it: `streams::line`.)
    #[cfg(feature = "diagnostics")]
    streams::made(len);
    if crate::inplace::level() >= 1 {
        let mut map = loose_write_waited();
        *seen = (LOOSE_CHANGED.load(Ordering::SeqCst), key);
        if let Some(shadow) = map.get(&key) {
            note(shadow);
            return Some(shadow.clone());
        }
        if let Some(placed) = crate::inplace::place_for(start, len, true) {
            let shadow = Arc::new(Shadow::placed(placed, start, len, true));
            note(&shadow);
            map.insert(key, shadow.clone());
            LOOSE_MOVED.fetch_add(1, Ordering::SeqCst);
            return Some(shadow);
        }
    }
    let shadow = making::made(false, || made_window(start, len))?;
    let mut map = loose_write_waited();
    // (What this answers, with what it inserts: no other change comes while
    // the lock is held.)
    *seen = (LOOSE_CHANGED.load(Ordering::SeqCst), key);
    if let Some(there) = map.get(&key) {
        let there = there.clone();
        note(&there);
        drop(map);
        crate::host::retire(shadow);
        return Some(there);
    }
    note(&shadow);
    map.insert(key, shadow.clone());
    LOOSE_MOVED.fetch_add(1, Ordering::SeqCst);
    Some(shadow)
}

/// A new window of title memory `[start, start + len)` outside buffers, not
/// in place ([`loose`] tries that first): one buffer in the card's memory
/// filled through the bus, two sides with the card's in card memory the CPU
/// maps, the card's side alone, or a buffer in the PC's memory with or
/// without a side on the card. Not yet in [`LOOSE`].
fn made_window(start: u64, len: u64) -> Option<Arc<Shadow>> {
    // One buffer in the card's memory, filled by the CPU through the bus.
    if let Some((buffer, data)) = window_mapped_for(len) {
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} mapped on the card"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        shadow.window = true;
        shadow.mapped = true;
        return Some(Arc::new(shadow));
    }
    // Two sides, the card's in card memory the CPU maps, if asked for
    // (`VICTORY_REBAR_WINDOWS`, [`rebar`]).
    if rebar::windows()
        && cards()
        && let Some(shadow) = rebar_copy(start, len, len, true)
    {
        let shadow = Arc::new(shadow);
        card_joins(&shadow);
        return Some(shadow);
    }
    // Thin ([`card_thin_windows`]): the card's side alone, and title memory
    // for the CPU's. (Asked once: the room is counted.)
    let asked = card_thin_windows().then(|| window_card_for(len));
    let (buffer, data, card) = match asked {
        Some(Some(on_card)) => {
            crate::host::name(&on_card, || format!("title memory {start:#x}+{len:#x} on the card, thin"));
            (on_card, start as *mut u8, Some(Card::new(None, len)))
        }
        Some(None) => {
            let (buffer, data) = host()?.shared_buffer(len)?;
            crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
            (buffer, data, None)
        }
        None => {
            let (buffer, data) = host()?.shared_buffer(len)?;
            crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
            // With room for windows on the card (`window_card_most`): shaders get a
            // buffer there, and the one just made is the CPU's side.
            match window_card_for(len) {
                Some(on_card) => {
                    crate::host::name(&on_card, || format!("title memory {start:#x}+{len:#x} on the card"));
                    (on_card, data, Some(Card::new(Some(buffer), len)))
                }
                None => (buffer, data, None),
            }
        }
    };
    let card = card.map(|card| card.counted_at(3));
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        "loose memory copied to the host"
    );
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.card = card;
    let shadow = Arc::new(shadow);
    if shadow.card.is_some() {
        card_joins(&shadow);
    }
    Some(shadow)
}

/// Copies of single buffer views' own bytes ([`exact`]), by (start,
/// bytes), each with the asking that last took it; and the askings so far.
#[allow(clippy::type_complexity)]
static EXACT: Mutex<(u64, BTreeMap<(u64, u64), (Arc<Shadow>, u64)>)> = Mutex::new((0, BTreeMap::new()));

/// Since the last frame line: askings for such copies, and copies made.
static EXACT_STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A copy of the title memory `[address, address + len)` that starts at
/// `address` itself: for a buffer view whose bytes do not start on an
/// element of the copy its buffer has (`descriptor/host.rs` `view_home`).
/// A host view counts its first element from its buffer's start; a console
/// view starts at any address, and the title places views at ring
/// positions inside its big GPU heap. Such a view was refused and its slot
/// read zeros ("buffer view not on an element of its host copy", in every
/// run; upstream VIctory 86a5ed6 found its meshlet culling constants and
/// colour-bake parameter blocks among them and gives each a copy of its
/// own bytes, as here).
///
/// The copy is brought up to date and written back like any other (a list
/// refreshes the copy its view's slot shows, `buffer_copy`). Kept by
/// (start, bytes) for as long as a list or a slot holds it; of the others,
/// those not asked for lately go once there are many (ring positions
/// change every frame).
pub(crate) fn exact(address: u64, len: u64) -> Option<Arc<Shadow>> {
    /// Copies kept before the idle ones are looked for, and the askings an
    /// idle one stays for.
    const MANY: usize = 256;
    const LATELY: u64 = 512;
    /// The largest, and no view the title made on purpose: off its dwords.
    const MOST: u64 = 64 << 20;
    if len == 0 || len > MOST || !address.is_multiple_of(4) {
        return None;
    }
    EXACT_STATS[0].fetch_add(1, Ordering::Relaxed);
    let mut guard = EXACT.lock().unwrap_or_else(|e| e.into_inner());
    let (tick, map) = &mut *guard;
    *tick += 1;
    let now = *tick;
    if let Some((shadow, used)) = map.get_mut(&(address, len)) {
        *used = now;
        shadow.used.store(crate::host::moment(), Ordering::Relaxed);
        return Some(shadow.clone());
    }
    if map.len() >= MANY {
        // Held by the map alone (no list), its buffer by the copy alone (no
        // slot shows it), and not asked for lately.
        let before = map.len();
        map.retain(|_, (shadow, used)| {
            Arc::strong_count(shadow) > 1 || crate::host::references(&shadow.buffer) > 1 || *used + LATELY > now
        });
        if map.len() != before {
            EXACT_GONE.fetch_add(1, Ordering::SeqCst);
        }
    }
    let (buffer, data) = host()?.shared_buffer(len.next_multiple_of(256))?;
    crate::host::name(&buffer, || format!("title view {address:#x}+{len:#x}"));
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let shadow = Arc::new(Shadow::new(buffer, data, gpu, address, len));
    map.insert((address, len), (shadow.clone(), now));
    EXACT_STATS[1].fetch_add(1, Ordering::Relaxed);
    OWN_MADE.fetch_add(1, Ordering::Relaxed);
    Some(shadow)
}

/// Copies of single views' bytes made since the start.
pub(crate) static OWN_MADE: AtomicU64 = AtomicU64::new(0);

/// With the frame line: the buffer views that got a copy of their own
/// bytes ([`exact`]), per frame over `frames`, and the copies kept now.
/// Nothing while there are none. (Diagnostics builds: first the lines of
/// root views' streams, [`streams::line`], and of the waits at the windows'
/// table, [`making::line`].)
pub(crate) fn exact_line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        streams::line(frames);
        making::line(frames);
    }
    let [asked, made] = [0, 1].map(|i| EXACT_STATS[i].swap(0, Ordering::Relaxed));
    if asked == 0 {
        return;
    }
    let kept = EXACT.lock().unwrap_or_else(|e| e.into_inner()).1.len();
    tracing::info!(
        "buffer views off their copy's elements (they were refused and read zeros; VICTORY_VIEW_BYTES=0 refuses them again): \
         {:.1} asked for per frame, {:.1} copies of their own bytes made per frame, {kept} kept",
        asked as f64 / frames,
        made as f64 / frames
    );
}

#[cfg(test)]
mod window_tests {
    use super::{
        WINDOW, cover, default_card_limits_mb, grid, holder, longest_tail, reach_of,
        resolve_card_limits, tail_of, unsized_window, window_of,
    };

    #[test]
    fn card_limits_scale_with_local_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        // Unknown (WARP / query failure) and <= 12 GiB keep the 12 GB baseline.
        assert_eq!(default_card_limits_mb(None), (16, 512));
        assert_eq!(default_card_limits_mb(Some(8 * GIB)), (16, 512));
        assert_eq!(default_card_limits_mb(Some(11 * GIB)), (16, 512));
        assert_eq!(default_card_limits_mb(Some(12 * GIB)), (16, 512));

        // 16 GB tier (> 12 GiB, < 20 GiB), including WDDM budgets around 13.5–15 GiB.
        assert_eq!(default_card_limits_mb(Some(13 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(14 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(15 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(16 * GIB)), (4, 2048));

        // 24–32+ GB tier (>= 20 GiB): 1 MiB min, 25% of budget capped at 8192 MiB.
        assert_eq!(default_card_limits_mb(Some(20 * GIB)), (1, 5120));
        assert_eq!(default_card_limits_mb(Some(24 * GIB)), (1, 6144));
        assert_eq!(default_card_limits_mb(Some(32 * GIB)), (1, 8192));
        assert_eq!(default_card_limits_mb(Some(48 * GIB)), (1, 8192));

        // Explicit env overrides always win, clamp min to >= 1 MiB, and saturate on overflow.
        assert_eq!(resolve_card_limits(Some(32 * GIB), Some(8), Some(4096)), (8 * MIB, 4096 * MIB));
        assert_eq!(resolve_card_limits(Some(12 * GIB), Some(0), Some(1024)), (MIB, 1024 * MIB));
        assert_eq!(resolve_card_limits(None, Some(u64::MAX), Some(u64::MAX)), (u64::MAX, u64::MAX));
        assert_eq!(resolve_card_limits(None, None, None), (16 * MIB, 512 * MIB));
    }

    /// `VICTORY_CARD_ROOM_AUTO`: 18% of budgets of 12 GiB or less for title
    /// buffers, between 512 and 2,048 MiB, the tiers above; 9% for windows
    /// from 8 GiB on, at most 1,024 MiB (trustno1-coder/VIctory-NVIDIA
    /// 22035389's figures).
    #[test]
    fn card_room_follows_the_budget() {
        use super::{auto_buffer_room_mb, auto_window_room_mb};
        const GIB: u64 = 1 << 30;
        assert_eq!(auto_buffer_room_mb(None), None);
        assert_eq!(auto_buffer_room_mb(Some(2 * GIB)), Some(512));
        assert_eq!(auto_buffer_room_mb(Some(6 * GIB)), Some(1105));
        assert_eq!(auto_buffer_room_mb(Some(8 * GIB)), Some(1474));
        assert_eq!(auto_buffer_room_mb(Some(11229 << 20)), Some(2021));
        assert_eq!(auto_buffer_room_mb(Some(12 * GIB)), Some(2048));
        assert_eq!(auto_buffer_room_mb(Some(13 * GIB)), None);
        assert_eq!(auto_window_room_mb(None), 0);
        assert_eq!(auto_window_room_mb(Some(6 * GIB)), 0);
        assert_eq!(auto_window_room_mb(Some(8 * GIB)), 737);
        assert_eq!(auto_window_room_mb(Some(11229 << 20)), 1010);
        assert_eq!(auto_window_room_mb(Some(24 * GIB)), 1024);
    }

    /// An ask that may take any window takes the longest that holds all of
    /// it, and none that holds only a part.
    #[test]
    fn an_ask_takes_the_longest_window_that_holds_it() {
        let cell = 0xd_1200_0000u64;
        let (ask, end) = (cell + 0x9_0000, cell + 0xb_0000);
        assert_eq!(holder([].into_iter(), ask, end), None);
        let there = [
            (cell, 0x4_0000),            // ends below the ask
            (cell + 0x8_0000, 0x2_0000), // holds its first half only
            (cell + 0x8_0000, 0x4_0000), // holds it
            (cell + 0x4_0000, 0x10_0000), // holds it, longer
            (cell + 0xa_0000, 0x40_0000), // begins above it
        ];
        assert_eq!(holder(there.into_iter(), ask, end), Some((cell + 0x4_0000, 0x10_0000)));
        // Of two as long, the one that begins lower.
        let two = [(cell + 0x8_0000, 0x8_0000), (cell + 0x4_0000, 0x8_0000)];
        assert_eq!(holder(two.into_iter(), ask, end), Some((cell + 0x4_0000, 0x8_0000)));
    }

    /// What windows lie over counts each byte once.
    #[test]
    fn overlapping_windows_cover_their_memory_once() {
        assert_eq!(cover([].into_iter()), 0);
        let apart = [(0x10_0000u64, 0x4_0000u64), (0x20_0000, 0x4_0000)];
        assert_eq!(cover(apart.into_iter()), 0x8_0000);
        // One inside another, one overlapping its end, one touching.
        let over = [
            (0x10_0000u64, 0x10_0000u64),
            (0x14_0000, 0x4_0000),
            (0x1c_0000, 0x8_0000),
            (0x24_0000, 0x4_0000),
        ];
        assert_eq!(cover(over.into_iter()), 0x18_0000);
    }

    /// A tail runs from the ask's page to the end of its 4 MiB cell, and an
    /// ask takes the longest tail there is that holds it.
    #[test]
    fn tails_run_to_the_cells_end_and_the_longest_is_taken() {
        let cell = 0xd_1200_0000u64;
        let ask = cell + 0x12_3456;
        assert_eq!(tail_of(ask, ask + 1, 0), (cell + 0x10_0000, WINDOW - 0x10_0000));
        // The cell's first page: the whole cell, the window there always was.
        assert_eq!(tail_of(cell + 0xffff, cell + 0x1_0000, 0), (cell, WINDOW));
        let end = cell + WINDOW;
        let tail = |from: u64| (cell + from, WINDOW - from);
        // Nothing there, or only tails that begin above the ask.
        assert_eq!(longest_tail([].into_iter(), ask, ask + 1, 0), None);
        assert_eq!(longest_tail([tail(0x20_0000)].into_iter(), ask, ask + 1, 0), None);
        // The longest of those that hold the ask; windows that do not reach
        // the cell's end (cut on a finer grid for asks with a length) and
        // windows of other cells are not tails.
        let there = [
            (cell - WINDOW, WINDOW),
            (cell, 0x4_0000),
            tail(0x8_0000),
            tail(0x10_0000),
            (cell + 0x10_0000, 0x4_0000),
            tail(0x20_0000),
        ];
        assert_eq!(longest_tail(there.into_iter(), ask, ask + 1, 0), Some(tail(0x8_0000)));
        let (start, bytes) = tail(0x8_0000);
        assert!(start <= ask && start + bytes == end);
        // The whole cell's window is the longest tail of all.
        let with_whole = [(cell, WINDOW), tail(0x8_0000)];
        assert_eq!(longest_tail(with_whole.into_iter(), ask, ask + 1, 0), Some((cell, WINDOW)));
    }

    /// With a reach, an ask without a length reads past the end of its
    /// 4 MiB cell: a mesh's vertex block that begins 128 KiB below the line
    /// and is 1.1 MB long (a van's, in a frame captured upstream) lies whole
    /// in its window.
    #[test]
    fn an_unsized_ask_reads_past_its_cells_end() {
        let cell = 0xc_9a80_0000u64;
        let (ask, block) = (cell + 0x3e_0040, 1_155_028u64);
        // Without one (the default): the window ends with the cell, 131,008
        // bytes on.
        assert_eq!(reach_of(None), 0);
        let (start, bytes) = unsized_window(ask, 0);
        assert_eq!((start, bytes), (cell, WINDOW));
        assert_eq!(start + bytes - ask, 131_008);
        assert!(start + bytes < ask + block);
        // With 2 MiB the block is whole, and so is one of the reach's length
        // that begins on the cell's last byte.
        let reach = reach_of(Some(2048));
        assert_eq!(reach, 2 << 20);
        let (start, bytes) = unsized_window(ask, reach);
        assert_eq!((start, bytes), (cell, WINDOW + reach));
        assert!(start + bytes >= ask + block);
        let last = cell + WINDOW - 1;
        let (start, bytes) = unsized_window(last, reach);
        assert!(start == cell && start + bytes >= last + reach);
        // Every ask of a cell names the same window.
        assert_eq!(unsized_window(cell, reach), unsized_window(last, reach));
        // A tail reaches as far, and is the longest tail there.
        let tail = tail_of(ask, ask + 1, reach);
        assert_eq!(tail, (cell + 0x3c_0000, 0x4_0000 + reach));
        assert_eq!(longest_tail([(cell, WINDOW), tail].into_iter(), ask, ask + 1, reach), Some(tail));
        // The setting: multiples of 64 KiB up to 4 MiB; 0 or anything else,
        // none.
        assert_eq!(reach_of(Some(0)), 0);
        assert_eq!(reach_of(Some(1024)), 1 << 20);
        assert_eq!(reach_of(Some(4096)), 4 << 20);
        for bad in [1, 100, 8192] {
            assert_eq!(reach_of(Some(bad)), 0, "{bad}");
        }
    }

    /// The setting takes powers of two from 64 KiB to 4 MiB; anything else
    /// leaves the grid as it was.
    #[test]
    fn the_grid_is_a_power_of_two_or_the_default() {
        assert_eq!(grid(None), WINDOW);
        assert_eq!(grid(Some(4096)), WINDOW);
        assert_eq!(grid(Some(1024)), 1 << 20);
        assert_eq!(grid(Some(256)), 256 << 10);
        assert_eq!(grid(Some(64)), 64 << 10);
        for bad in [0, 32, 100, 1000, 8192] {
            assert_eq!(grid(Some(bad)), WINDOW, "{bad}");
        }
    }

    /// A window holds its ask and is cut on the grid; on the default grid
    /// it is the window there always was.
    #[test]
    fn windows_hold_their_ask_on_the_grid() {
        let (address, end) = (0xd_1234_5678u64, 0xd_1234_5678u64 + 0x9000);
        assert_eq!(window_of(address, end, WINDOW), (0xd_1200_0000, 4 << 20));
        assert_eq!(window_of(address, end, 1 << 20), (0xd_1230_0000, 1 << 20));
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 256 << 10));
        // An ask across a grid line takes both cells.
        let end = address + 0x4_0000;
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 512 << 10));
        for g in [64u64 << 10, 256 << 10, 1 << 20, WINDOW] {
            let (start, len) = window_of(address, end, g);
            assert!(start <= address && start + len >= end);
            assert!(start % g == 0 && len % g == 0);
        }
    }
}

/// For device-removed reports: the copy of title memory whose host range
/// starts closest below host GPU address `va`, and where `va` is in it.
pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers()
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}
