//! The refresh of copies in the card's memory done by the card from title
//! memory opened in place (`VICTORY_CARD_MERGE`, off by default): stage B of
//! the research on the card reading title memory (docs/cpu-research, 06
//! "Stage B", 16 design 5, 17 item 7).
//!
//! What it replaces. A copy in the card's memory (`crate::shadow::cards`)
//! is refreshed on the CPU: the pages the write watch or the guards say the
//! title wrote are copied out of title memory into its CPU side, whole or
//! by the words that changed, and what changed is taken again into memory
//! of the submission's own and copied up to the card's side
//! (`crate::host::send`). For the heap of 174 MB and its kin that is two
//! copies of every byte on the submitting thread and its helpers (run card-3:
//! 73-93 MB a frame sent, about 3 ms of it the taking alone).
//!
//! What is done instead, for a copy whose title memory can be opened as a
//! host heap ([`side_for`]): the refresh still asks which pages were
//! written, and the same runs it would have copied are handed to the card
//! with what the CPU would have done with each ([`rule::Mode`]): all of it,
//! the words that changed, or each 4 KiB page whole where it changed
//! anywhere (the landing's echo check). One pass of ours per copy ([`MERGE`])
//! then does that on the card, before the submission's lists, word by word:
//! title memory (in place), the CPU's side (what was last sent) and the
//! card's side are read, and where the CPU would have copied, the card's
//! side and the CPU's side take title memory's word. The pieces it may have
//! changed are hashed again in the same list, as those that were sent up.
//! The CPU copies no byte of these runs.
//!
//! Which bytes the card ends with: the same as before, which the tests of
//! [`rule`] check against what `Shadow::take`, `take_landed` and `copy`
//! do. Ranges shaders of flights in the air may write are left out by the
//! refresh itself (`Shadow::update`), as before: so the merge never touches
//! what the relay's landings put into the CPU's side and title memory, nor
//! what the title's bytes under flights' writes put there
//! (`Shadow::merge_under_writes`). `VICTORY_CARD_MERGE_KEEP=1` changes one
//! thing (off: as before): a word a shader changed since it was last sent is
//! left the shader's, where the title's refresh of changed words puts the
//! title's over it (see [`keep`]).
//!
//! Who writes the CPU's side. The pass, for the runs it is given; the CPU,
//! as before, only in ranges shaders are declared to write (landings, the
//! title's bytes under flights' writes, copies at their place). Those two
//! never meet: a pass is given only ranges that were not declared when it
//! was prepared, and a CPU writer of the CPU's side first waits for every
//! pass in the air that was given a word of what it writes ([`copy_writing`]).
//! A word the CPU writes is then also read by a send of its own as before,
//! never by the card at another time.
//!
//! What the pass reads, and when. Title memory as it is when the card comes
//! to the pass, not when the submission was prepared. For the title's own
//! CPU that is as on the console (its card reads memory when it runs). Our
//! own writes into title memory while later submissions are prepared (the
//! title's buffer copies done on the CPU, copies at their place, steps that
//! may write anything) would reach the card early: the reason
//! `VICTORY_INPLACE=2` is not for late wait and the relay, where shaders
//! read title memory directly and the flights' rules cannot see it. Here no
//! shader of the title's reads the memory in place, only our pass does,
//! and Kelvaroq's rule is taken (stellarr-studio/kelvaroq patch 0063,
//! `blocked_by` -> `WHY_READ`): such a write first waits for every pass in
//! the air that reads what it writes ([`title_writing`]), on our own fence,
//! signalled right behind the pass. El1xr's rule (the copies done on the card
//! at their place, kylepelham/El1xr 0f10672e `VICTORY_PORT_CONSTANTS_ORDER`)
//! would need title memory written by the card too; the wait needs nothing
//! new, and is counted on the frame line (it should be rare: a pass runs a
//! frame ahead at most, and copies into the heap's runs are few).
//!
//! Within the submission being prepared, our writes come after its
//! refreshes and before its pass. A title buffer copy done on the CPU sends
//! its bytes up whole anyway (`crate::shadow::send_copied`), so the card gets
//! them as before. A copy at its place in a list must not reach the card's
//! side ahead of its place: what this submission's refreshes handed to the
//! card there is done on the CPU first, from the bytes before the copy
//! ([`placed_writing`]). Steps that may write anything (`Step::Run`) wait for
//! the passes in the air; what they write in this submission's runs reaches
//! the card at the pass (before: at the next refresh after them, or a
//! submission later). That is the one order that differs; such steps already settle the
//! flights (`blocked_by`: `WHY_RUN`), and how often one writes a copy in the
//! card's memory is not known.
//!
//! Beside the other switches:
//! - `VICTORY_CARD_RECORD_SEND`: when the sync list goes to the send thread
//!   the pass does too ([`Job`], `sender::send_merge`), handed over right
//!   behind it, so the queue holds sync list, pass, lists in that order
//!   either way; without it the pass goes on the queue after a drain.
//! - `VICTORY_LAZY_COMPARE_MB`: the pieces the pass may change are hashed
//!   again only where `lazy` lets them (`lazy::hold_back`, asked in plan
//!   order on the submitting thread, as for a send), and the copies are
//!   swept with those sent up, so a piece shaders wrote that its compare has
//!   not reached yet is still found.
//! - `VICTORY_ONE_JOIN`, `VICTORY_FLUSH_BESIDE`, `VICTORY_HEAP_WARM`:
//!   refreshes on helpers, the thread beside or the warm-up thread hand their
//!   runs over (under the side's lock) as on the submitting thread; every
//!   one is joined before the steps that write title memory and before the
//!   plan takes the runs (`Host::card_before`), as for the CPU's copies.
//! - `VICTORY_SEND_DMA`: such a copy's sends are taken by the CPU, not the
//!   copy engine (`send::take` gives way): the copy queue does not wait for
//!   the drawing queue, where a pass writes the CPU side. What the CPU takes
//!   was written by the CPU after its waits here ([`copy_writing`]).
//!   `VICTORY_SEND_FUSED`: the refresh's arena is written only on the CPU's
//!   way (`Shadow::take` hands its runs over first); [`Shadow::refresh_on_cpu`]
//!   drops the records over what it writes, as every CPU-side writer does.
//! - `VICTORY_WC_NO_BACK`: ranges left on the card are not declared, so the
//!   pass may be given them; it then puts title memory's pages over the
//!   shaders' bytes there exactly as the CPU's send did.
//!
//! Which copies: those [`crate::inplace::open_source`] can open. `1`: view
//! memory that is one run of one section (the 174 MB heap is: El1xr
//! `port.rs`), opened through a view of ours, so the title's views keep
//! their guards. `2`: private memory committed whole too, opened in place:
//! guards cannot sit there any more (`VirtualProtect` fails with error 87),
//! which is fine while private memory is only write-watched, and the title
//! cannot protect or free it. Not with the diagnostics that read the CPU's
//! side as the refresh left it (`VICTORY_UPCOPY_CHECK`, `VICTORY_REFRESH_CHECK`
//! skips such copies). When the title maps other pages there
//! (`crate::inplace::title_memory_freeing`) the copy goes back to the CPU's
//! refresh for good at the next submission, after the passes in the air.
//!
//! Not run in the title: this is written from the code alone. What a card
//! run has to show is listed in the commit that brought it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

use super::*;
use crate::shadow::Shadow;

pub(crate) mod rule;
pub(crate) use rule::Mode;

/// `VICTORY_CARD_MERGE`: 0 (unset) off; 1 copies of view memory that is one
/// run of a section; 2 also of private memory committed whole. Read once:
/// whether a copy's title memory is opened is decided when the copy is
/// made. With `VICTORY_AB` naming it (diagnostics) the memory is opened
/// as for 1, and the merge is used or not phase by phase ([`in_use`]).
pub(crate) fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = std::env::var("VICTORY_CARD_MERGE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        #[cfg(feature = "diagnostics")]
        if level == 0 && crate::ab::bit("VICTORY_CARD_MERGE").is_some() {
            return 1;
        }
        level
    })
}

/// Whether the copies opened for it are merged on the card now: at a
/// submission's start, a copy taken off waits for its passes in the air and
/// is the CPU's from there on; one taken on is the card's from its next
/// refresh.
fn in_use() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_CARD_MERGE") {
        return on;
    }
    level() > 0
}

/// `VICTORY_CARD_MERGE_KEEP=1` (off; also by `VICTORY_AB`): in runs of the
/// words that changed, a word the card's side holds otherwise than it was
/// sent (a shader stored there without a declared write) stays as the card
/// has it, and where title memory holds what the card does that becomes what
/// was sent. Off, the title's word goes over it, as the CPU's refresh does.
///
/// This is the "shader wins" rule asked for stage B. It is not what the
/// tree does today: `VICTORY_SEND_CHANGED`, which sends only changed words,
/// was turned off after the room lost its light (run tile1-0), because a
/// title writing a value over the same value then never reached the card.
/// Here only copies already sending changed words (`keep_stores`) are
/// affected; compare captures before keeping it on.
fn keep() -> bool {
    crate::asked!("VICTORY_CARD_MERGE_KEEP")
}

/// The pass: one group of 64 threads per chunk (at most 4 KiB, inside one
/// page of title memory: [`rule::chunks`]), each thread every 64th word.
/// `rule::merge_chunk` is the same in Rust, and its tests say why it
/// leaves both sides as the refresh and the send did. A word only partly in
/// the chunk is written by atomics, so that two chunks sharing it (two runs
/// that meet inside a word) each change only their bytes.
pub(crate) const MERGE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Part : register(b0) {
    uint first;   // this dispatch's first chunk
    uint bias;    // where the copy's offset 0 lies in `title`, in bytes (a multiple of 4)
    uint keep;    // VICTORY_CARD_MERGE_KEEP
    uint unused;
};
// Per chunk: offset in the copy, bytes (1 to 4096), what to do (1 the words
// that changed, 2 the chunk whole if any word changed, 3 the chunk whole), 0.
ByteAddressBuffer chunks : register(t0);
// Title memory in place.
ByteAddressBuffer title : register(t1);
RWByteAddressBuffer card : register(u0);
// The CPU's side: what the card's side was last sent.
RWByteAddressBuffer sent : register(u1);
// Bytes of card sides changed (64 bits), chunks that changed any.
RWByteAddressBuffer counts : register(u2);
#define WORDS 17
groupshared uint differs;
groupshared uint changed;

uint inside(uint w, uint lo, uint hi) {
    uint m = 0u;
    [unroll] for (uint b = 0u; b < 4u; ++b) {
        uint a = w + b;
        if (a >= lo && a < hi) m |= 0xFFu << (b * 8u);
    }
    return m;
}

uint nonzero_bytes(uint x) {
    return ((x & 0xFFu) != 0u ? 1u : 0u) + ((x & 0xFF00u) != 0u ? 1u : 0u) + ((x & 0xFF0000u) != 0u ? 1u : 0u) + ((x & 0xFF000000u) != 0u ? 1u : 0u);
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint thread : SV_GroupIndex) {
    uint4 e = chunks.Load4((first + group.x) * 16u);
    uint lo = e.x;
    uint hi = e.x + e.y;
    uint mode = e.z;
    uint base = lo & ~3u;
    if (thread == 0u) {
        differs = 0u;
        changed = 0u;
    }
    uint t[WORDS];
    uint s[WORDS];
    uint m[WORDS];
    uint diff = 0u;
    [unroll] for (uint k = 0u; k < WORDS; ++k) {
        uint w = base + (thread + k * 64u) * 4u;
        m[k] = w < hi ? inside(w, lo, hi) : 0u;
        t[k] = 0u;
        s[k] = 0u;
        [branch] if (m[k] != 0u) {
            t[k] = title.Load(bias + w);
            s[k] = sent.Load(w);
            diff |= (t[k] ^ s[k]) & m[k];
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (diff != 0u) InterlockedOr(differs, 1u);
    GroupMemoryBarrierWithGroupSync();
    bool whole = mode == 3u || (mode == 2u && differs != 0u);
    uint mine = 0u;
    [unroll] for (uint j = 0u; j < WORDS; ++j) {
        uint w = base + (thread + j * 64u) * 4u;
        uint mask = m[j];
        uint d = (t[j] ^ s[j]) & mask;
        [branch] if (mask != 0u && (whole || (mode == 1u && d != 0u))) {
            uint now = card.Load(w);
            bool shader = keep != 0u && mode == 1u && ((now ^ s[j]) & mask) != 0u;
            bool to_card = !shader && ((now ^ t[j]) & mask) != 0u;
            bool to_sent = d != 0u && (!shader || ((now ^ t[j]) & mask) == 0u);
            if (to_card) {
                mine += nonzero_bytes((now ^ t[j]) & mask);
                if (mask == 0xFFFFFFFFu) {
                    card.Store(w, t[j]);
                } else {
                    card.InterlockedAnd(w, ~mask | t[j]);
                    card.InterlockedOr(w, t[j] & mask);
                }
            }
            if (to_sent) {
                if (mask == 0xFFFFFFFFu) {
                    sent.Store(w, t[j]);
                } else {
                    sent.InterlockedAnd(w, ~mask | t[j]);
                    sent.InterlockedOr(w, t[j] & mask);
                }
            }
        }
    }
    if (mine != 0u) InterlockedAdd(changed, mine);
    GroupMemoryBarrierWithGroupSync();
    if (thread == 0u && changed != 0u) {
        uint was;
        counts.InterlockedAdd(0u, changed, was);
        if (was + changed < was) counts.InterlockedAdd(4u, 1u);
        counts.InterlockedAdd(8u, 1u);
    }
}
"#;

/// The pass's pipeline, our fence behind the passes, and the counts the
/// card keeps (PC memory, mapped).
struct Kit {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    fence: ID3D12Fence,
    counts: (ID3D12Resource, usize),
}

// SAFETY: D3D12 objects are free-threaded; the mapping is read only.
unsafe impl Send for Kit {}
// SAFETY: as above.
unsafe impl Sync for Kit {}

fn kit() -> Option<&'static Kit> {
    static KIT: OnceLock<Option<Kit>> = OnceLock::new();
    KIT.get_or_init(|| {
        let host = crate::host::host()?;
        let made = (|| -> windows::core::Result<Kit> {
            let code = compile(MERGE, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
            // SAFETY: the code lives through the calls; the root signature
            // is inside it.
            unsafe {
                let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code)?;
                let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })?;
                name(&pso, || "victory: copies in the card's memory merged from title memory in place".into());
                let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                let (counts, data) = host.shared_buffer(1 << 16).ok_or_else(windows::core::Error::empty)?;
                name(&counts, || "the card's merge: what it changed".into());
                Ok(Kit { root, pso, fence, counts: (counts, data as usize) })
            }
        })();
        made.map_err(|e| tracing::warn!(error = %e, "VICTORY_CARD_MERGE: the pass could not be made; copies are refreshed on the CPU")).ok()
    })
    .as_ref()
}

/// What a copy in the card's memory merged on the card has beside it.
pub(crate) struct Side {
    /// Its title memory, opened; `None` once given up.
    source: Mutex<Option<crate::inplace::Source>>,
    /// Runs (offsets in the copy) the next pass is to do, as the refresh
    /// would have copied them.
    runs: Mutex<Vec<(usize, usize, Mode)>>,
    /// Whether refreshes hand their runs to the card (else they copy on the
    /// CPU, as before). Changed only at a submission's start ([`take`]).
    active: AtomicBool,
    /// The title maps other pages there: given up at the next submission.
    lost: AtomicBool,
}

impl Side {
    /// Whether refreshes of the copy hand their runs to the card.
    pub(crate) fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// The refresh would have done `mode` with offsets `[from, to)`.
    pub(crate) fn push(&self, from: usize, to: usize, mode: Mode) {
        if from < to {
            self.runs.lock().unwrap_or_else(|e| e.into_inner()).push((from, to, mode));
        }
    }

    /// What of the runs not yet given to a pass lies in offsets `[from, to)`,
    /// taken out of them.
    fn carve(&self, from: usize, to: usize) -> Vec<(usize, usize, Mode)> {
        rule::carve(&mut self.runs.lock().unwrap_or_else(|e| e.into_inner()), from, to)
    }
}

/// The copies with a side.
static COPIES: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

/// A side for a copy in the card's memory of title memory `[start, start +
/// len)`, if [`level`] asks for one and the memory can be opened. Called
/// where the copy is made.
pub(crate) fn side_for(start: u64, len: u64) -> Option<Box<Side>> {
    if level() == 0 || upcheck::on() || refresh_check_on() {
        return None;
    }
    let host = crate::host::host()?;
    kit()?;
    // The views as they are while the memory is opened. Not waited for: the
    // caller holds the copies' table, which the runtime's remapping takes.
    let Some(_reading) = crate::watch::title_memory_reading_now() else {
        STATS[12].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    match crate::inplace::open_source(&host.device, start, len, level() >= 2) {
        Ok(source) => {
            let n = STATS[11].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    "VICTORY_CARD_MERGE: a copy in the card's memory is refreshed by the card from title memory in place"
                );
            }
            Some(Box::new(Side {
                source: Mutex::new(Some(source)),
                runs: Mutex::default(),
                active: AtomicBool::new(in_use()),
                lost: AtomicBool::new(false),
            }))
        }
        Err(why) => {
            let n = STATS[12].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::info!(start = format_args!("{start:#x}"), len, why, "VICTORY_CARD_MERGE: a copy in the card's memory stays refreshed on the CPU");
            }
            None
        }
    }
}

/// `VICTORY_REFRESH_CHECK`: it reads the CPU's side right after a refresh.
fn refresh_check_on() -> bool {
    std::env::var_os("VICTORY_REFRESH_CHECK").is_some_and(|v| v == "1")
}

/// `shadow`, which has a side, among the copies merged on the card.
pub(crate) fn joins(shadow: &Arc<Shadow>) {
    COPIES.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(shadow));
}

/// Title memory `[at, at + len)` is about to show other pages: the copies
/// merged from there are given up at the next submission.
pub(crate) fn freeing(at: usize, len: usize) {
    if STATS[11].load(Ordering::Relaxed) == 0 {
        return;
    }
    let end = at.saturating_add(len);
    for shadow in COPIES.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|w| w.upgrade()) {
        let (start, bytes) = shadow.span();
        if (start as usize) < end
            && at < (start + bytes) as usize
            && let Some(side) = shadow.merge_side()
        {
            side.lost.store(true, Ordering::Release);
        }
    }
}

/// A pass on its way: our fence's value behind it, the title memory it reads
/// (whole words: for each copy its number and its spans of title memory, in
/// order and apart, and the lowest and highest address of all), the copies
/// it names and the memory of its chunks, kept until the card has run it.
struct InAir {
    value: u64,
    bounds: (usize, usize),
    spans: Vec<(u64, Vec<(usize, usize)>)>,
    _copies: Vec<Arc<Shadow>>,
    memory: Option<Upload>,
}

impl InAir {
    /// Whether it reads a word of title memory `[a, b)` (of copy `id`, if
    /// given).
    fn reads(&self, id: Option<u64>, a: usize, b: usize) -> bool {
        if b <= self.bounds.0 || self.bounds.1 <= a {
            return false;
        }
        self.spans.iter().filter(|s| id.is_none_or(|id| s.0 == id)).any(|(_, spans)| {
            let i = spans.partition_point(|s| s.1 <= a);
            spans.get(i).is_some_and(|s| s.0 < b)
        })
    }
}

static IN_AIR: Mutex<Vec<InAir>> = Mutex::new(Vec::new());
/// The lowest and highest title address the passes in the air read (both 0:
/// none), for a look without the lock: our title buffer copies are some
/// 13,000 a frame, few of them into memory merged on the card.
static BOUNDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// The value the next pass signals.
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Forgets the passes the card has run.
fn prune(in_air: &mut Vec<InAir>, kit: &Kit) {
    // SAFETY: a live fence.
    let done = unsafe { kit.fence.GetCompletedValue() };
    let mut spare = Vec::new();
    in_air.retain_mut(|p| {
        if p.value > done {
            return true;
        }
        spare.extend(p.memory.take());
        false
    });
    let lo = in_air.iter().map(|p| p.bounds.0).min().unwrap_or(0);
    let hi = in_air.iter().map(|p| p.bounds.1).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Release);
    BOUNDS[1].store(hi, Ordering::Release);
    if !spare.is_empty() {
        let mut kept = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        kept.extend(spare);
        kept.sort_by_key(|m| std::cmp::Reverse(m.size));
        kept.truncate(8);
    }
}

/// Waits until the card has run every pass in the air that reads a word of
/// title memory `[a, b)` (of copy `id`, if given); `at` the place of the
/// count on the frame line.
fn wait_for(id: Option<u64>, a: usize, b: usize, at: usize) {
    if b <= BOUNDS[0].load(Ordering::Acquire) || BOUNDS[1].load(Ordering::Acquire) <= a {
        return;
    }
    let Some(kit) = kit() else { return };
    let value = {
        let mut in_air = IN_AIR.lock().unwrap_or_else(|e| e.into_inner());
        prune(&mut in_air, kit);
        // (The newest first: the first that reads it is the one to wait for.)
        in_air.iter().rev().find(|p| p.reads(id, a, b)).map(|p| p.value)
    };
    let Some(value) = value else { return };
    let started = std::time::Instant::now();
    // SAFETY: a live fence; a null event makes the call return when the
    // fence has the value (the pass is on the queue already, behind work
    // that waits for nothing of the CPU's).
    let _ = unsafe { kit.fence.SetEventOnCompletion(value, HANDLE::default()) };
    STATS[at].fetch_add(1, Ordering::Relaxed);
    STATS[at + 1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Title memory a write of `[at, end)` writes: that, and the 64 KiB pages
/// the title shows at other addresses too (a pass may read the same
/// physical bytes through a copy at another view); all of it when a page is
/// shown in too many views to list.
fn written(at: usize, end: usize) -> Vec<(usize, usize)> {
    const PAGE: usize = 1 << 16;
    let mut out = vec![(at, end)];
    match crate::inplace::other_views(at, end) {
        Some(others) => out.extend(others.into_iter().map(|o| (o, o.saturating_add(PAGE)))),
        None => out.push((0, usize::MAX)),
    }
    out
}

/// We are about to write title memory `[at, at + len)` while a submission
/// is prepared (`usize::MAX` bytes: anywhere): passes in the air that read
/// it, at this address or another view of its pages, are waited for, so
/// that what they give earlier submissions is not what this one writes
/// (Kelvaroq's rule; see the module).
pub(crate) fn title_writing(at: usize, len: usize) {
    if BOUNDS[1].load(Ordering::Acquire) == 0 {
        return;
    }
    if len == usize::MAX {
        return wait_for(None, 0, usize::MAX, 3);
    }
    for (a, b) in written(at, at.saturating_add(len)) {
        wait_for(None, a, b, 3);
    }
}

/// A copy at its place in a list (`place`) is about to write title memory
/// `[at, at + len)` while its submission is prepared: as [`title_writing`],
/// and what refreshes of this submission handed to the card there (or at
/// another view of its pages) is done on the CPU now, from the bytes before
/// the copy. Draws ahead of the copy's place read those (the card side takes
/// the copy's bytes only at its place: what `VICTORY_COPIES_IN_PLACE` is
/// for); the pass would read title memory after the copy.
pub(crate) fn placed_writing(at: usize, len: usize) {
    title_writing(at, len);
    if STATS[11].load(Ordering::Relaxed) == 0 {
        return;
    }
    let ranges = written(at, at.saturating_add(len));
    let copies: Vec<Arc<Shadow>> = COPIES.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|w| w.upgrade()).collect();
    for shadow in copies {
        let (start, bytes) = shadow.span();
        let (start, stop) = (start as usize, (start + bytes) as usize);
        let Some(side) = shadow.merge_side().filter(|s| s.active()) else { continue };
        for &(at, end) in &ranges {
            if stop <= at || end <= start {
                continue;
            }
            for (a, b, mode) in side.carve(at.max(start) - start, end.min(stop) - start) {
                STATS[9].fetch_add((b - a) as u64, Ordering::Relaxed);
                shadow.refresh_on_cpu(a, b, mode);
            }
        }
    }
}

/// The CPU is about to write offsets `[from, to)` of `shadow`'s CPU side (a
/// landing, the title's bytes under flights' writes, a copy at its place):
/// passes in the air given a word of it are waited for.
pub(crate) fn copy_writing(shadow: &Shadow, from: usize, to: usize) {
    if shadow.merge_side().is_none() || from >= to {
        return;
    }
    let start = shadow.span().0 as usize;
    wait_for(Some(shadow.id()), (start + from) & !3, (start + to).next_multiple_of(4), 5);
}

/// Upload memory for a pass's chunks, mapped.
struct Upload {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
}

// SAFETY: a D3D12 object and its mapping, with one owner at a time.
unsafe impl Send for Upload {}

static SPARE: Mutex<Vec<Upload>> = Mutex::new(Vec::new());

fn upload(host: &Host, size: u64) -> Option<Upload> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    let size = size.max(1 << 20).next_power_of_two();
    let (buffer, data) = host.upload_buffer(size)?;
    name(&buffer, || "the card's merge: its chunks".into());
    Some(Upload { buffer, data: data as usize, size })
}

/// One copy's part of a pass.
struct Entry {
    shadow: Arc<Shadow>,
    /// Its first chunk and how many.
    first: u32,
    chunks: u32,
    /// Where its title memory is (the buffer placed over it), and the bytes
    /// from there to the copy's first.
    source: u64,
    bias: u32,
    /// What it covers, joined (offsets): hashed again after.
    ranges: Vec<(usize, usize)>,
}

/// A submission's pass, made by [`take`], recorded and sent by
/// [`Pass::record`].
pub(super) struct Pass {
    entries: Vec<Entry>,
    memory: Upload,
}

/// At a submission's start (`Host::card_before`, `sent_as` its number with
/// the relay): the runs the copies merged on the card were given by the
/// refreshes, as a pass; and a copy given up (the switch off, or other pages
/// mapped there) goes back to the CPU, after its passes in the air.
pub(super) fn take(host: &Host, sent_as: u64) -> Option<Pass> {
    if STATS[11].load(Ordering::Relaxed) == 0 {
        return None;
    }
    let on = in_use();
    let copies: Vec<Arc<Shadow>> = {
        let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
        copies.retain(|w| w.strong_count() > 0);
        copies.iter().filter_map(|w| w.upgrade()).collect()
    };
    #[allow(clippy::type_complexity)]
    let mut entries: Vec<(Arc<Shadow>, Vec<[u32; 4]>, u64, u32, Vec<(usize, usize)>, Vec<(usize, usize, Mode)>)> = Vec::new();
    for shadow in copies {
        let Some(side) = shadow.merge_side() else { continue };
        let lost = side.lost.load(Ordering::Acquire);
        if lost || !on {
            let was = side.active.swap(false, Ordering::AcqRel);
            let runs = std::mem::take(&mut *side.runs.lock().unwrap_or_else(|e| e.into_inner()));
            if was || !runs.is_empty() || lost {
                // The CPU's side is the CPU's again once the card is done
                // with it; what was handed over is copied as before.
                copy_writing(&shadow, 0, shadow.span().1 as usize);
                STATS[7].fetch_add(u64::from(was), Ordering::Relaxed);
                for (a, b, mode) in rule::segments(&runs) {
                    STATS[8].fetch_add((b - a) as u64, Ordering::Relaxed);
                    shadow.refresh_on_cpu(a, b, mode);
                }
            }
            if lost && side.source.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() {
                STATS[13].fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        let source = side.source.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| (s.gpu, s.bias));
        let Some((gpu, bias)) = source else { continue };
        // (Taken on again: from the next refresh, which this one comes after.)
        if !side.active.swap(true, Ordering::AcqRel) {
            continue;
        }
        let runs = std::mem::take(&mut *side.runs.lock().unwrap_or_else(|e| e.into_inner()));
        if runs.is_empty() {
            continue;
        }
        let segments = rule::segments(&runs);
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(segments.len());
        for &(a, b, _) in &segments {
            match ranges.last_mut() {
                Some(last) if last.1 >= a => last.1 = last.1.max(b),
                _ => ranges.push((a, b)),
            }
        }
        STATS[0].fetch_add(ranges.iter().map(|r| (r.1 - r.0) as u64).sum(), Ordering::Relaxed);
        // A fetch sent before this pass finds these bytes older on the card
        // than on the CPU's side, as with a send (`Shadow::card_merge_relay`).
        shadow.card_sent_note(sent_as, &ranges);
        let chunks = rule::chunks(shadow.span().0 as usize, &segments);
        entries.push((shadow, chunks, gpu, bias as u32, ranges, segments));
    }
    let total: usize = entries.iter().map(|e| e.1.len()).sum();
    if total == 0 {
        return None;
    }
    let Some(memory) = upload(host, (total * 16) as u64) else {
        // No memory for the chunks: this once the CPU does them, as before.
        for (shadow, _, _, _, _, segments) in entries {
            copy_writing(&shadow, 0, shadow.span().1 as usize);
            for (a, b, mode) in segments {
                STATS[8].fetch_add((b - a) as u64, Ordering::Relaxed);
                shadow.refresh_on_cpu(a, b, mode);
            }
        }
        return None;
    };
    let mut at = 0u32;
    let mut out = Vec::with_capacity(entries.len());
    for (shadow, chunks, source, bias, ranges, _) in entries {
        // SAFETY: inside the memory, which has room for every chunk.
        unsafe { std::ptr::copy_nonoverlapping(chunks.as_ptr(), (memory.data as *mut [u32; 4]).add(at as usize), chunks.len()) };
        out.push(Entry { shadow, first: at, chunks: chunks.len() as u32, source, bias, ranges });
        at += chunks.len() as u32;
    }
    STATS[1].fetch_add(u64::from(at), Ordering::Relaxed);
    STATS[2].fetch_add(out.len() as u64, Ordering::Relaxed);
    Some(Pass { entries: out, memory })
}

impl Pass {
    /// The copies it names (`Host::card_before` keeps them with the plan,
    /// and `lazy`'s sweep looks at them as at those sent up).
    pub(super) fn copies(&self) -> impl Iterator<Item = &Arc<Shadow>> {
        self.entries.iter().map(|e| &e.shadow)
    }

    /// Of a plan, on the submitting thread under the submission lock (and
    /// with the relay under the order of the queue, after the send it is
    /// numbered with): everything the pass's list records, fixed now, as
    /// the sync list is (`card_rec`): the copies' sides, and the pieces to
    /// hash again, of which `lazy` holds back those still to be compared
    /// (`lazy::hold_back`, asked in plan order, as the sync list asks it).
    /// The pass is known to be in the air from here ([`title_writing`] and
    /// [`copy_writing`] wait for its value, which [`Job::run`] signals).
    pub(super) fn prepare(self, work: &CardWork, list: Prelude, lazy_min: Option<u64>) -> Option<Job> {
        let kit = kit()?;
        let mut jobs = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let Some((staging, before, _)) = e.shadow.card_sides() else { continue };
            let hash = before.map(|before| {
                let runs = crate::shadow::joined_piece_runs(e.ranges.iter().map(|&(a, b)| e.shadow.card_run(a, b)).collect());
                let runs = if lazy::taken(&e.shadow, lazy_min) { lazy::hold_back(&e.shadow, runs) } else { runs };
                (before, e.shadow.card_hash_size() as u32, runs)
            });
            jobs.push(Part {
                card: e.shadow.buffer.clone(),
                staging: staging.clone(),
                first: e.first,
                chunks: e.chunks,
                source: e.source,
                bias: e.bias,
                hash,
            });
        }
        // What it reads, by whole words of title memory, in order and
        // apart (the ranges are, and stay so once widened and joined).
        let mut spans = Vec::with_capacity(self.entries.len());
        let mut bounds = (usize::MAX, 0usize);
        for e in &self.entries {
            let (id, start) = (e.shadow.id(), e.shadow.span().0 as usize);
            let mut words: Vec<(usize, usize)> = Vec::with_capacity(e.ranges.len());
            for &(a, b) in &e.ranges {
                let (a, b) = ((start + a) & !3, (start + b).next_multiple_of(4));
                match words.last_mut() {
                    Some(last) if last.1 >= a => last.1 = last.1.max(b),
                    _ => words.push((a, b)),
                }
            }
            if let (Some(first), Some(last)) = (words.first(), words.last()) {
                bounds = (bounds.0.min(first.0), bounds.1.max(last.1));
            }
            spans.push((id, words));
        }
        let value = NEXT.fetch_add(1, Ordering::Relaxed);
        let chunks = self.memory.buffer.clone();
        let mut in_air = IN_AIR.lock().unwrap_or_else(|e| e.into_inner());
        prune(&mut in_air, kit);
        in_air.push(InAir {
            value,
            bounds,
            spans,
            _copies: self.entries.into_iter().map(|e| e.shadow).collect(),
            memory: Some(self.memory),
        });
        // (Under the lock, so that a look that finds them outside runs
        // after a prune that saw this pass.)
        BOUNDS[0].store(in_air.iter().map(|p| p.bounds.0).min().unwrap_or(0), Ordering::Release);
        BOUNDS[1].store(in_air.iter().map(|p| p.bounds.1).max().unwrap_or(0), Ordering::Release);
        Some(Job {
            list,
            parts: jobs,
            chunks,
            keep: u32::from(keep()),
            root: work.root.clone(),
            pso: work.pso.clone(),
            differs: work.differs.0.clone(),
            value,
        })
    }
}

/// One copy's part of a [`Job`].
struct Part {
    card: ID3D12Resource,
    staging: ID3D12Resource,
    first: u32,
    chunks: u32,
    source: u64,
    bias: u32,
    /// Its hashes, their bytes, and the runs of pieces to hash again.
    hash: Option<(ID3D12Resource, u32, Vec<crate::shadow::CardSpan>)>,
}

/// A pass ready to be recorded and put on the queue ([`Pass::prepare`]): by
/// the send thread with `VICTORY_CARD_RECORD_SEND` (`sender::send_merge`,
/// handed over behind the plan's sync list and ahead of its submission's
/// lists, so the queue has sync list, pass, lists, in that order), else at
/// once on the submitting thread. It takes no lock of ours: a thread waiting
/// for its value while holding one cannot stop it.
pub(super) struct Job {
    /// The plan's own list (a second reference; given back by
    /// `Host::card_done` after the plan's fence, signalled behind this).
    list: Prelude,
    parts: Vec<Part>,
    /// The chunks' memory (held in the air until the value is reached).
    chunks: ID3D12Resource,
    keep: u32,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    differs: ID3D12Resource,
    value: u64,
}

// SAFETY: D3D12 objects (free-threaded); the list is the plan's own,
// recorded by one thread before it goes to the queue; the copies are held
// by the pass's entry in the air.
unsafe impl Send for Job {}

impl Job {
    /// Records the pass with the hashes of the pieces it may have changed
    /// for the copies whose shader writes are compared, puts it on the queue
    /// and signals our fence behind it. A list that cannot be recorded ends
    /// the run, after the value is signalled for whoever waits for it.
    pub(super) fn run(self, host: &Host) {
        let Some(kit) = kit() else { return };
        // SAFETY: the plan's own list, whose last run finished; live
        // buffers, and every chunk lies in its copy's buffers and title
        // memory's opened pages.
        let recorded = unsafe { self.record(kit) };
        match recorded {
            // SAFETY: a closed list of ours.
            Ok(list) => unsafe { super::card_time::execute(&host.queue, super::card_time::MERGE, &[Some(list)]) },
            Err(e) => {
                // SAFETY: our queue and fence.
                let _ = unsafe { host.queue.Signal(&kit.fence, self.value) };
                fail(format_args!("the card's merge of copies in its memory could not be recorded ({e})"));
            }
        }
        // SAFETY: our queue and fence.
        if let Err(e) = unsafe { host.queue.Signal(&kit.fence, self.value) } {
            fail(format_args!("the card's merge of copies in its memory could not be followed by a signal ({e})"));
        }
    }

    /// # Safety
    /// As [`Job::run`]'s.
    unsafe fn record(&self, kit: &Kit) -> windows::core::Result<ID3D12CommandList> {
        let (allocator, list) = &self.list;
        // SAFETY: the caller's.
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            list.SetComputeRootSignature(&kit.root);
            list.SetPipelineState(&kit.pso);
            list.SetComputeRootShaderResourceView(1, self.chunks.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(5, kit.counts.0.GetGPUVirtualAddress());
            for p in &self.parts {
                list.SetComputeRootShaderResourceView(2, p.source);
                list.SetComputeRootUnorderedAccessView(3, p.card.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, p.staging.GetGPUVirtualAddress());
                const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                let mut done = 0;
                while done < p.chunks {
                    let n = (p.chunks - done).min(MOST);
                    let constants = [p.first + done, p.bias, self.keep, 0];
                    list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    list.Dispatch(n, 1, 1);
                    done += n;
                }
            }
            // The pieces it may have changed are hashed again, as those
            // sent up are (`card_rec::SyncList`).
            let hashed: Vec<&Part> = self.parts.iter().filter(|p| p.hash.is_some()).collect();
            if !hashed.is_empty() {
                let read: Vec<_> = hashed
                    .iter()
                    .map(|p| transition(&p.card, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE))
                    .collect();
                list.ResourceBarrier(&read);
                list.SetComputeRootSignature(&self.root);
                list.SetPipelineState(&self.pso);
                list.SetComputeRootUnorderedAccessView(3, self.differs.GetGPUVirtualAddress());
                for p in hashed {
                    let Some((before, size, runs)) = &p.hash else { continue };
                    list.SetComputeRootShaderResourceView(1, p.card.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                    CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                    CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                    for run in runs {
                        card_pass(list, run, *size, 0, 0);
                    }
                }
            }
            list.Close()?;
            list.cast()
        }
    }
}

/// Since the last frame-rate line: bytes handed to the card, chunks, copies
/// passed; waits of title writes for passes and their microseconds; waits of
/// CPU-side writes and their microseconds; copies given back to the CPU,
/// their bytes copied there; bytes done on the CPU ahead of copies at their
/// place ([`placed_writing`]); (unused). Since the start: copies opened
/// ([11]), turned down ([12]), let go because other pages were mapped ([13]).
static STATS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

/// What the card's counts said at the last line: bytes changed, chunks.
#[cfg(feature = "diagnostics")]
static SEEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The frame-rate line's own line for the merge (`split_line`).
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    if level() == 0 {
        return;
    }
    let s: Vec<u64> = STATS.iter().enumerate().map(|(i, s)| if i < 11 { s.swap(0, Ordering::Relaxed) } else { s.load(Ordering::Relaxed) }).collect();
    // What the card counted (read as the card may be adding to it: high
    // half, low, high again until it holds still).
    let card = kit().map(|kit| {
        let at = kit.counts.1 as *const u32;
        // SAFETY: the counts' mapping, which the card only adds to.
        let read = |i: usize| unsafe { at.add(i).read_volatile() };
        let bytes = loop {
            let hi = read(1);
            let lo = read(0);
            if read(1) == hi {
                break (u64::from(hi) << 32) | u64::from(lo);
            }
        };
        [bytes, u64::from(read(2))]
    });
    let [bytes, chunks] = card.unwrap_or_default();
    let merged = bytes.wrapping_sub(SEEN[0].swap(bytes, Ordering::Relaxed));
    let changed = chunks.wrapping_sub(SEEN[1].swap(chunks, Ordering::Relaxed)) & 0xffff_ffff;
    tracing::info!(
        "copies in the card's memory merged by the card per frame (VICTORY_CARD_MERGE={}, KEEP {}): {:.1} MB handed to it in {:.0} chunks of {:.1} copies, \
         {:.2} MB the card changed in {:.0} chunks (counted on the card, as it ran them); waits for its passes: {:.1} by our title writes ({:.2} ms), {:.1} by \
         writes of CPU sides ({:.2} ms); {:.1} copies given back to the CPU ({:.1} MB copied there), {:.1} KB done on the CPU ahead of copies at their \
         place; {} copies opened ({} MB in place), {} turned down, {} \
         let go (other pages mapped)",
        level(),
        keep(),
        s[0] as f64 / 1048576.0 / frames,
        s[1] as f64 / frames,
        s[2] as f64 / frames,
        merged as f64 / 1048576.0 / frames,
        changed as f64 / frames,
        s[3] as f64 / frames,
        s[4] as f64 / 1e3 / frames,
        s[5] as f64 / frames,
        s[6] as f64 / 1e3 / frames,
        s[7] as f64 / frames,
        s[8] as f64 / 1048576.0 / frames,
        s[9] as f64 / 1024.0 / frames,
        s[11],
        crate::inplace::merge_bytes() >> 20,
        s[12],
        s[13],
    );
}
