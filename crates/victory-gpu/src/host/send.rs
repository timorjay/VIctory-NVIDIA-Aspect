//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

/// Masked pages ([`crate::masked`]): each [`MASKED`] bytes, its copy's offset
/// and words, then a bit for each word (32 words a dword), then the words.
/// A thread for each word; a word whose bit is set is stored, no other.
/// (Biskwit/VIctory-reloaded 649f5df.)
const MASKED_STORE: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint pages; };
ByteAddressBuffer masked : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint page = group.x / 16u;
    uint word = (group.x % 16u) * 64u + thread.x;
    if (page >= pages) return;
    uint base = at + page * 4240u;
    uint2 head = masked.Load2(base);
    if (word >= head.y) return;
    uint bits = masked.Load(base + 16u + (word / 32u) * 4u);
    if (((bits >> (word % 32u)) & 1u) == 0u) return;
    card.Store(head.x + word * 4u, masked.Load(base + 144u + word * 4u));
}
"#;

/// The bytes of a masked page in a submission's memory (`MASKED_STORE`).
const MASKED: u64 = 16 + 4 * (crate::masked::WORDS as u64 / 32) + 4 * crate::masked::WORDS as u64;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| made(host, SCATTER, "victory: changed words sent to the card")).as_ref()
}

/// The masked pages' pass.
fn masked_pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| made(host, MASKED_STORE, "victory: the title's words of masked pages sent to the card")).as_ref()
}

/// A compute pass of `source` (its root signature inside), named `called`.
fn made(host: &Host, source: &str, called: &'static str) -> Option<Pass> {
    let code = compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
    // SAFETY: the code lives through the calls; the root signature is
    // inside it.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
        let pso: ID3D12PipelineState = host
            .device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .ok()?;
        name(&pso, || called.into());
        Some(Pass { root, pso })
    }
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    /// When it was given back last ([`give_back`], ms).
    spare_since: u64,
    /// With [`dma`]: as many bytes in the card's memory, which the copy
    /// engine copies the runs into, at the same offsets (made when first
    /// needed).
    card: Option<ID3D12Resource>,
    /// With [`fused`]: the arena's memory the refreshes wrote this
    /// submission's runs into, kept with it until it has run.
    riders: Vec<Memory>,
}

impl Memory {
    /// Bytes it holds, in the PC's memory and the card's.
    fn held(&self) -> u64 {
        let own = if self.card.is_some() { 2 * self.size } else { self.size };
        own + self.riders.iter().map(Memory::held).sum::<u64>()
    }
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { 256 << 20 } else { 768 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default, also on PCs whose memory the card shares is small (it would cost
/// those 5 ms a frame there too).
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame. At least
    // `VICTORY_SEND_MIN_MB` (8; a submission sends about 1 MB in the world,
    // and some 90 are in flight with the relay: list review CC-5).
    let size = size.max(send_min()).next_power_of_two();
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
        spare_since: 0,
        card: None,
        riders: Vec::new(),
    })
}

/// The smallest send memory made, in bytes ([`memory`]).
fn send_min() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_SEND_MIN_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(8).clamp(1, 64) << 20
    })
}

/// Lets go of all spare send memory, for a commit the system refused
/// ([`crate::free_spare_memory`]); the bytes let go.
pub(crate) fn let_go_spare() -> u64 {
    let gone = std::mem::take(&mut *SPARE.lock().unwrap_or_else(|e| e.into_inner()));
    gone.iter().map(|m| m.size).sum()
}

/// The submission has run.
pub(super) fn give_back(mut memory: Memory) {
    for rider in std::mem::take(&mut memory.riders) {
        give_back(rider);
    }
    let now = crate::host::now_ms();
    memory.spare_since = now;
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(Memory::held).sum::<u64>() > kept() {
        spare.remove(0);
    }
    // What no submission took for a while goes (`VICTORY_SEND_SPARE_S`, 10;
    // 0: kept up to the limit, as before): the sends of loading are some
    // hundred MB a frame and those of the world one or two, and a buffer of
    // the loading's 256 MB was kept for the whole of a 21-minute run (list
    // review M-3). Submissions come many times a second, so one in use is
    // never this old.
    let idle = spare_idle_ms();
    if idle > 0 {
        spare.retain(|m| now.saturating_sub(m.spare_since) < idle);
    }
}

/// [`give_back`]'s idle time, in ms.
fn spare_idle_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_SEND_SPARE_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(10) * 1000
    })
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), its pairs (where in the memory, how many), its masked pages
/// (where in the memory, how many; [`crate::masked`]), and the runs that
/// refreshes wrote into the arena (offset in the copy, arena memory, offset
/// in it, bytes; [`fused`]), which are not in `runs` then.
#[derive(Debug, PartialEq)]
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
    masked: (u64, u32),
    fused: Vec<(usize, u32, u64, usize)>,
}

/// Whether the CPU's long copies of [`take`] run on the kept threads while
/// the thread that prepares the submission records the list that sends them,
/// and are waited for before that list is closed ([`Own::settle`];
/// `VICTORY_SEND_TAKE_BESIDE=1`, off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs: each take decides for itself).
///
/// ReZOnGithub/VIctory-lap 003e55a (ReZ, 28 Nov): `take` copied 17.6 MB a
/// frame at the title's boat mission out of the copies' CPU sides into the
/// sends' memory, 1.9 to 2.1 ms a frame of the preparing thread, which
/// copied part of the long takes itself and waited for the rest; the list it
/// records next names offsets only. A/B there: frame median -0.52 +-0.32 ms,
/// the preparing thread's time in the take 2.1 -> 0.5 ms a frame; another fork (`SEND_TAKE_BESIDE`): that thread -0.54 +-0.33 ms. Here
/// [`dma`] (on) has the copy engine copy most runs already: this takes the
/// CPU's remainder (copies the card merges into, those the engine could not
/// take), which the frame line's sends counts show.
fn take_beside() -> bool {
    crate::asked!("VICTORY_SEND_TAKE_BESIDE")
}

/// `VICTORY_SEND_TAKE_BESIDE_CHECK=1` (read once): the bytes copied beside
/// are compared with where they came from when they are waited for (which
/// reads the sends' write-combined memory: slow).
fn beside_check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SEND_TAKE_BESIDE_CHECK"))
}

/// `VICTORY_SEND_TAKE_BESIDE_CHECK`, since the start: takes compared when
/// they were waited for, bytes compared, and takes that were not the bytes
/// they came from (must be 0).
static BESIDE_CHECK: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    /// The CPU's long copies into `memory`, while they are not waited for
    /// ([`take_beside`]). (First: dropped, it waits, before the memory goes.)
    beside: Option<crate::shadow::Beside>,
    /// With [`beside_check`]: those copies (from, to, bytes).
    moved: Vec<(usize, usize, usize)>,
    memory: Memory,
    copies: Vec<Copy>,
    /// With [`dma`]: the value of the copy engine's fence behind the copies
    /// of the runs, which the drawing queue waits for, and per copy whether
    /// the engine copied its runs (else the CPU did, into the memory).
    copied: Option<u64>,
    by_engine: Vec<bool>,
    /// Per copy, the ranges of its masked pages ([`crate::masked`]), for
    /// their pieces to be hashed again.
    masked: Vec<Vec<(usize, usize)>>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Whether [`take`] lays the sends out in the memory in one walk of each
/// copy's ranges (`VICTORY_SEND_ONE_PASS=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs). The layout is
/// the same either way (`one_pass_lays_out_the_same`); it walked them two
/// to three times (the runs, the words, and the words again for each piece
/// of work), some 80,000 runs a frame. After tiadiff/VIctory-NVIDIA-LowStutter
/// e4d5707f0c and upstream PR 1345 (qlfu), which plan it in one pass ("copies
/// in the card's memory" 11.7-12.6 -> 8.7-11.4 ms there for the whole PR, of
/// which this is a small part); written here for this tree.
fn one_pass() -> bool {
    crate::asked!("VICTORY_SEND_ONE_PASS")
}

/// Where each copy's sends lie in the memory ([`take`]).
#[derive(Debug, PartialEq)]
struct Plan {
    copies: Vec<Copy>,
    /// The pieces of work of the pairs: the copy (its place in `dirty`), its
    /// ranges `[first, end)`, and where in the memory their pairs begin.
    work: Vec<(usize, usize, usize, u64)>,
    /// Bytes of memory; bytes of runs, runs, and words that go as pairs.
    size: u64,
    bytes: u64,
    runs: u64,
    words: u64,
}

/// [`Plan`] as [`take`] made it before [`one_pass`]: the runs, then the
/// words of each copy, then the pieces of work, each a walk of the ranges.
fn plan_before<A>(dirty: &[(A, crate::shadow::DirtyRanges)]) -> Plan {
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        for &(a, b) in ranges.iter().filter(|r| !short(r)) {
            runs.push((a, at, b - a));
            at += ((b - a) as u64).next_multiple_of(16);
        }
        let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
        copies.push(Copy { runs, pairs: (at, words as u32), masked: (0, 0), fused: Vec::new() });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    let mut work = Vec::new();
    for (c, ((_, ranges), copy)) in dirty.iter().zip(&copies).enumerate() {
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = copy.pairs.0;
        for (i, ranges) in ranges.chunks(RUNS_AT_A_TIME).enumerate() {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((c, i * RUNS_AT_A_TIME, i * RUNS_AT_A_TIME + ranges.len(), to));
                to += words as u64 * 8;
            }
        }
    }
    let bytes = copies.iter().flat_map(|c| &c.runs).map(|r| r.2 as u64).sum();
    let runs = copies.iter().map(|c| c.runs.len() as u64).sum();
    let words = copies.iter().map(|c| u64::from(c.pairs.1)).sum();
    Plan { copies, work, size: at, bytes, runs, words }
}

/// [`Plan`] in one walk of each copy's ranges ([`one_pass`]): a run is
/// placed as it comes, the words are counted by piece of work, and the
/// pieces, whose pairs lie behind the copy's runs, are moved there once the
/// runs are all placed.
fn plan_one_pass<A>(dirty: &[(A, crate::shadow::DirtyRanges)]) -> Plan {
    let mut plan = Plan { copies: Vec::with_capacity(dirty.len()), work: Vec::new(), size: 0, bytes: 0, runs: 0, words: 0 };
    let mut at = 0u64;
    for (c, (_, ranges)) in dirty.iter().enumerate() {
        let mut runs = Vec::new();
        let first = plan.work.len();
        // Words of the copy's pieces of work before this one, and in it.
        let (mut words, mut piece) = (0u64, 0u64);
        for (i, &(a, b)) in ranges.iter().enumerate() {
            if short(a, b - a) {
                piece += ((b - a) / 4) as u64;
            } else {
                runs.push((a, at, b - a));
                at += ((b - a) as u64).next_multiple_of(16);
                plan.bytes += (b - a) as u64;
            }
            if piece > 0 && ((i + 1) % RUNS_AT_A_TIME == 0 || i + 1 == ranges.len()) {
                plan.work.push((c, i / RUNS_AT_A_TIME * RUNS_AT_A_TIME, i + 1, words * 8));
                words += piece;
                piece = 0;
            }
        }
        for work in &mut plan.work[first..] {
            work.3 += at;
        }
        plan.runs += runs.len() as u64;
        plan.words += words;
        plan.copies.push(Copy { runs, pairs: (at, words as u32), masked: (0, 0), fused: Vec::new() });
        at += (words * 8).next_multiple_of(16);
    }
    plan.size = at;
    plan
}

/// Takes what `dirty` sends up out of the CPU sides, and the words of the
/// masked pages that the send numbered `sent_as` took ([`crate::masked`]).
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)], sent_as: u64) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    let mut plan = if one_pass() { plan_one_pass(dirty) } else { plan_before(dirty) };
    // The masked pages, behind everything else.
    let masked: Vec<Vec<crate::masked::Masked>> = match crate::masked::EVER.load(Ordering::Relaxed) {
        true => dirty.iter().map(|(shadow, _)| shadow.card_masks_of(sent_as)).collect(),
        false => Vec::new(),
    };
    if masked.iter().any(|m| !m.is_empty()) {
        masked_pass(host)?;
    }
    for (copy, pages) in plan.copies.iter_mut().zip(&masked) {
        copy.masked = (plan.size, pages.len() as u32);
        plan.size += pages.len() as u64 * MASKED;
    }
    if plan.size == 0 {
        return None;
    }
    // The runs the refreshes wrote into the arena already, out of `runs`.
    let riders = if FUSED_EVER.load(Ordering::Relaxed) { fuse(dirty, &mut plan.copies) } else { Vec::new() };
    let mut memory = memory(host, plan.size)?;
    memory.riders = riders;
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    // Per copy, whether it is thin (`crate::shadow::card_thin_on`): its
    // bytes are title memory's then, read by the fault-safe copy. (Asked
    // before where its bytes are: a copy seen as not thin has its side.)
    let thin: Vec<bool> = dirty.iter().map(|(shadow, _)| shadow.card_thin()).collect();
    let work: Vec<(usize, &[(usize, usize)], usize, bool)> = plan
        .work
        .iter()
        .map(|&(c, first, end, to)| (dirty[c].0.card_data() as usize, &dirty[c].1[first..end], memory.data + to as usize, thin[c]))
        .collect();
    let one = |i: usize| {
        let (from, ranges, to, thin) = work[i];
        let mut to = to as *mut [u32; 2];
        if thin {
            let mut words = [0u8; SHORT];
            for &(a, b) in ranges.iter().filter(|r| short(r)) {
                let words = &mut words[..b - a];
                // (What is not there reads as zeros.)
                if !read_into((from + a) as *const u8, words) {
                    words.fill(0);
                    read_there((from + a) as *const u8, words);
                }
                for (k, word) in words.chunks_exact(4).enumerate() {
                    // SAFETY: inside the memory, as below.
                    unsafe {
                        to.write([(a + 4 * k) as u32, u32::from_le_bytes([word[0], word[1], word[2], word[3]])]);
                        to = to.add(1);
                    }
                }
            }
            return;
        }
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    crate::land::each_under(work.len(), &one);
    // The masked pages: their heads and masks here, their words copied out
    // of the CPU side, which the thread that asked alone writes there.
    let mut words: Vec<(usize, usize, usize)> = Vec::new();
    for (((shadow, _), copy), pages) in dirty.iter().zip(&plan.copies).zip(&masked) {
        let from = shadow.card_data() as usize;
        for (i, page) in pages.iter().enumerate() {
            let to = memory.data + (copy.masked.0 + i as u64 * MASKED) as usize;
            // SAFETY: inside the memory, which has `MASKED` bytes for each
            // page.
            unsafe {
                (to as *mut [u32; 4]).write_unaligned([page.at as u32, page.words, 0, 0]);
                ((to + 16) as *mut [u32; crate::masked::WORDS / 32]).write_unaligned(page.mask);
            }
            words.push((from + page.at, to + 144, 4 * page.words as usize));
        }
    }
    if !words.is_empty() {
        DMA[6].fetch_add(words.len() as u64, Ordering::Relaxed);
        if crate::safecopy::stream() {
            crate::shadow::copy_all_streamed(words);
        } else {
            crate::shadow::copy_all(words);
        }
    }
    STATS[0].fetch_add(plan.bytes, Ordering::Relaxed);
    STATS[1].fetch_add(plan.runs, Ordering::Relaxed);
    STATS[2].fetch_add(plan.words, Ordering::Relaxed);
    // A copy the card merges into (`VICTORY_CARD_MERGE`, `crate::host::merge`)
    // gives way: a pass of an earlier submission may still be writing its
    // CPU side on the drawing queue, and the copy queue does not wait for
    // that queue; the CPU's copy here reads the bytes as they are now, as
    // before. The engine copies the others.
    let by_engine: Vec<bool> = match dma() {
        true => dirty
            .iter()
            .zip(&plan.copies)
            .zip(&thin)
            .map(|(((shadow, _), copy), &thin)| !copy.runs.is_empty() && shadow.merge_side().is_none() && !thin)
            .collect(),
        false => Vec::new(),
    };
    let copied = if by_engine.iter().any(|&e| e) { engine::copy(host, &mut memory, dirty, &plan.copies, &by_engine) } else { None };
    let by_engine = if copied.is_some() { by_engine } else { Vec::new() };
    let mut beside = None;
    let mut moved = Vec::new();
    {
        let mut moves: Vec<(usize, usize, usize)> = Vec::with_capacity(plan.runs as usize);
        for (i, ((shadow, _), copy)) in dirty.iter().zip(&plan.copies).enumerate() {
            if by_engine.get(i).copied().unwrap_or(false) {
                continue;
            }
            let from = shadow.card_data() as usize;
            if thin[i] {
                // Runs of a thin copy the arena had no note for: out of title
                // memory, the way that survives its pages going.
                for &(a, to, n) in &copy.runs {
                    copy_mapped((memory.data + to as usize) as *mut u8, (from + a) as *const u8, n, false);
                    crate::shadow::THIN[1].fetch_add(n as u64, Ordering::Relaxed);
                }
                continue;
            }
            moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        }
        // (The memory is write-combined, in the PC's memory or the card's.)
        if take_beside() {
            // On the kept threads, waited for before the list that sends them
            // is closed (`Own::settle`).
            if beside_check() {
                moved = moves.clone();
            }
            beside = Some(crate::shadow::copy_all_beside(moves, crate::safecopy::stream()));
        } else if crate::safecopy::stream() {
            crate::shadow::copy_all_streamed(moves);
        } else {
            crate::shadow::copy_all(moves);
        }
    }
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    let masked = masked.iter().map(|pages| pages.iter().map(|p| (p.at, p.at + 4 * p.words as usize)).collect()).collect();
    Some(Own { beside, moved, memory, copies: plan.copies, copied, by_engine, masked })
}

/// Whether a refresh of a copy in the card's memory writes the runs it
/// changed into an arena of the submission's as well, while the bytes are
/// in the cache, so that [`take`] copies only what no refresh wrote there
/// (`VICTORY_SEND_FUSED=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs). Research 10 §5.2: `take` re-reads the
/// runs out of the CPU sides, cold by then, and copies them on the
/// submitting thread (about 3 ms a frame for 73-93 MB, the note at
/// [`on_card`]); the refreshes run on the helpers.
///
/// What keeps the bytes the same: a refresh (`Shadow::take`) notes each run
/// it put in the arena (offsets in the copy, where in the arena, and the
/// arena's generation). Every other place that writes a CPU side (the same
/// places that wait in [`sends_copied`]) first lets go of the notes its
/// bytes overlap, so a note's bytes are the CPU side's bytes while it is
/// held. [`take`] uses a note only of the arena's current generation, and
/// a run only if notes cover all of it (in at most [`FUSED_PIECES`]
/// pieces); the rest is copied as before. The arena's memory then goes
/// with the submission and comes back when it has run, and the generation
/// moves on: notes of an arena handed over are never used again.
///
/// It rests on the refreshes of a submission being done (the helpers
/// joined) before its `take`, as they are: `take` runs in `card_before` on
/// the submitting thread. The landings, which write CPU sides on their own
/// thread, write only bytes neither dirty nor sent after their fetch, and
/// notes lie only in dirty bytes until `take` takes them; they let go of
/// what they overlap all the same. Not run in the title: to be checked
/// there with `VICTORY_REFRESH_CHECK=1` / `upcheck` and captures, against
/// the switch off.
pub(crate) fn fused() -> bool {
    own() && crate::asked!("VICTORY_SEND_FUSED")
}

/// Whether the arena was ever written ([`fused`]): else no note can be held.
static FUSED_EVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`FUSED_EVER`].
pub(crate) fn fused_ever() -> bool {
    FUSED_EVER.load(Ordering::Relaxed)
}

/// A run is taken from the arena in at most this many copies.
const FUSED_PIECES: usize = 4;

/// The arena of [`fused`]: its generation, its memory, the bytes used of
/// the last.
struct Arena {
    generation: u64,
    chunks: Vec<Memory>,
    used: u64,
}

static ARENA: Mutex<Arena> = Mutex::new(Arena { generation: 1, chunks: Vec::new(), used: 0 });

/// Room for `bytes` in the arena ([`fused`]): its generation, which memory,
/// the offset in it, where it is mapped. `None` if no memory could be had.
pub(crate) fn fused_room(bytes: u64) -> Option<(u64, u32, u64, *mut u8)> {
    let host = crate::host::host()?;
    let mut arena = ARENA.lock().unwrap_or_else(|e| e.into_inner());
    let used = arena.used;
    if !arena.chunks.last().is_some_and(|c| used + bytes <= c.size) {
        let chunk = memory(host, bytes)?;
        name(&chunk.buffer, || "bytes refreshes wrote for a submission to send up".into());
        arena.chunks.push(chunk);
        arena.used = 0;
    }
    FUSED_EVER.store(true, Ordering::Relaxed);
    let chunk = arena.chunks.len() - 1;
    let at = arena.used;
    arena.used += bytes.next_multiple_of(16);
    FUSED[0].fetch_add(bytes, Ordering::Relaxed);
    Some((arena.generation, chunk as u32, at, (arena.chunks[chunk].data + at as usize) as *mut u8))
}

/// Since the last line of [`log`]: bytes refreshes wrote into the arena,
/// bytes and runs sent out of it, runs the CPU copied for want of notes.
static FUSED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// [`take`]'s part of [`fused`]: takes the arena (its generation moves on),
/// and each run of `copies` that the copy's notes of that generation cover
/// goes from `runs` to `fused`. The arena's memory, for the submission.
fn fuse(dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)], copies: &mut [Copy]) -> Vec<Memory> {
    let (generation, chunks) = {
        let mut arena = ARENA.lock().unwrap_or_else(|e| e.into_inner());
        let generation = arena.generation;
        arena.generation += 1;
        arena.used = 0;
        (generation, std::mem::take(&mut arena.chunks))
    };
    for ((shadow, _), copy) in dirty.iter().zip(copies.iter_mut()) {
        let notes = shadow.card_fused_of(generation);
        if notes.is_empty() {
            continue;
        }
        // A thin copy's runs have no CPU side to come from instead
        // (`crate::shadow::card_thin_on`): as many pieces as it takes.
        let most = if shadow.card_thin() { usize::MAX } else { FUSED_PIECES };
        let Copy { runs, fused, .. } = copy;
        runs.retain(|&(a, _, n)| match covered(&notes, a, a + n, most) {
            Some(pieces) if pieces.iter().all(|p| (p.1 as usize) < chunks.len()) => {
                FUSED[1].fetch_add(n as u64, Ordering::Relaxed);
                FUSED[2].fetch_add(1, Ordering::Relaxed);
                fused.extend(pieces);
                false
            }
            _ => {
                FUSED[3].fetch_add(1, Ordering::Relaxed);
                true
            }
        });
    }
    chunks
}

/// Where in the arena `[a, b)` of a copy is, by its `notes` (from, to,
/// memory, offset; in order and apart): pieces (offset in the copy, memory,
/// offset in it, bytes), those that follow one another in one memory as
/// one. `None` if the notes leave a byte of it out, or it takes more than
/// `most` pieces ([`FUSED_PIECES`]).
fn covered(notes: &[(usize, usize, u32, u64)], a: usize, b: usize, most: usize) -> Option<Vec<(usize, u32, u64, usize)>> {
    let mut i = notes.partition_point(|n| n.1 <= a);
    let mut at = a;
    let mut pieces: Vec<(usize, u32, u64, usize)> = Vec::new();
    while at < b {
        let &(from, to, chunk, offset) = notes.get(i)?;
        if from > at {
            return None;
        }
        let end = to.min(b);
        let there = offset + (at - from) as u64;
        match pieces.last_mut() {
            Some(last) if last.1 == chunk && last.2 + last.3 as u64 == there => last.3 += end - at,
            _ => pieces.push((at, chunk, there, end - at)),
        }
        at = end;
        i += 1;
    }
    (pieces.len() <= most).then_some(pieces)
}

/// Whether the runs go from the copies' CPU sides into the submission's
/// memory by the card's copy engine, and not by the submitting thread
/// (on by default, `VICTORY_SEND_DMA=0` off; with `VICTORY_AB` naming it, on
/// and off while the title runs: a CPU side's writer waits for any send
/// copy still running, whichever way the next submission sends).
///
/// [`take`]'s memcpy of the runs cost the submitting thread about 3 ms a
/// frame for 73-93 MB (the note at [`on_card`]; research 06 stage A and
/// 10 §5.4a). Here they are copies on a copy queue of ours, recorded and
/// put on it at once, out of the CPU side (`shared_buffer`: write-back, in
/// the PC's memory) into memory of the submission's own in the card's
/// memory, at the offsets the memcpy used; the pairs stay as they are. The
/// drawing queue waits for the copy queue's fence before the list of sends
/// ([`Own::wait`]), whose copies then go from the card's memory to the
/// card's memory. That memory is as big as the submission's memory in the
/// PC's, and is kept with it ([`give_back`] counts both).
///
/// What keeps the bytes those of the submission: a CPU side is written
/// only by this crate's code, and each place that writes one waits first
/// for the copies put on the copy queue so far ([`sends_copied`]), so the
/// copies read the bytes as they were when they were taken, as the memcpy
/// did. Not run in the title: to be checked there with
/// `VICTORY_REFRESH_CHECK=1` / `upcheck` and captures, against the switch
/// off, and the waits counted in the line of [`log`].
pub(super) fn dma() -> bool {
    crate::toggled!("VICTORY_SEND_DMA")
}

/// Before a CPU side of a copy in the card's memory is written: returns
/// when every copy the copy engine was given for [`dma`] is done (at once
/// if none is running, as without the switch).
pub(crate) fn sends_copied() {
    engine::wait();
}

/// Whether the drawing queue's wait for the copy engine's copies of a
/// submission's sends ([`dma`]) is left out when the copies are known done
/// already (`VICTORY_SEND_WAIT_SKIP=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs).
///
/// Every submission whose sends the copy engine copies (27.7 a frame at the
/// test spot, 1 Dec) put a `Wait` for the engine's fence on the drawing
/// queue. On Windows 10 without hardware scheduling a wait between queues is
/// the system scheduler's: the drawing queue's later work goes to the card
/// once the scheduler has looked at the fence. Where the fence is passed
/// already when the wait would be put on the queue (the copies are small and
/// go to the engine while the submission is still being prepared), the wait
/// orders nothing: the copies are done, and work put on any queue after a
/// fence was seen passed runs after what the fence stood behind, as for a
/// copy waited for on the CPU. Then no wait is put on the queue. A fence not
/// passed yet is waited for on the card, as before.
///
/// Counted on [`log`]'s line: waits put on the queue, and those left out.
pub(super) fn wait_skip() -> bool {
    crate::asked!("VICTORY_SEND_WAIT_SKIP")
}

/// Since the last line of [`log`]: bytes and runs copied by the copy
/// engine, its submissions, waits for it before a CPU side was written and
/// their microseconds, submissions whose runs the CPU copied because the
/// engine could not.
/// (And masked pages sent, [`crate::masked`]; then the drawing queue's waits
/// for the engine put on it, and those left out, [`wait_skip`].)
static DMA: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];

/// The frame-rate line of [`dma`], [`one_pass`] and the streamed copy, if
/// one of them is on.
#[cfg(feature = "diagnostics")]
pub(super) fn log(frames: f64) {
    let d: Vec<f64> = DMA.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let m: Vec<f64> = crate::masked::MADE.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let f: Vec<f64> = FUSED.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if fused() || f[0] > 0.0 {
        tracing::info!(
            "sends written by the refreshes per frame (VICTORY_SEND_FUSED is {}): {:.1} MB into the arena, {:.1} MB in {:.0} runs \
             sent out of it, {:.0} runs copied by the submitting thread for want of notes",
            if fused() { "on" } else { "off" },
            f[0] / (1 << 20) as f64,
            f[1] / (1 << 20) as f64,
            f[2],
            f[3],
        );
    }
    if !dma() && !one_pass() && !crate::safecopy::stream() && !crate::masked::on() && d[2] == 0.0 && d[6] == 0.0 {
        return;
    }
    tracing::info!(
        "sends by the copy engine per frame (VICTORY_SEND_DMA is {}): {:.1} MB in {:.0} runs, {:.1} submissions, {:.1} waits \
         before a CPU side was written, {:.3} ms, {:.1} submissions copied by the CPU instead; VICTORY_SEND_ONE_PASS is {}, \
         VICTORY_STREAM_COPY is {}; the title's words under flights' writes by mask (VICTORY_UNDER_MASKS is {}): {:.0} masks \
         of 4 KiB made with {:.0} words, {:.0} sent; the drawing queue's waits for the engine: {:.1} put on it, {:.1} left \
         out as the copies were done (VICTORY_SEND_WAIT_SKIP is {})",
        if dma() { "on" } else { "off" },
        d[0] / (1 << 20) as f64,
        d[1],
        d[2],
        d[3],
        d[4] / 1000.0,
        d[5],
        if one_pass() { "on" } else { "off" },
        if crate::safecopy::stream() { "on" } else { "off" },
        if crate::masked::on() { "on" } else { "off" },
        m[0],
        m[1],
        d[6],
        d[7],
        d[8],
        if wait_skip() { "on" } else { "off" },
    );
}

/// The copy engine of [`dma`].
mod engine {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    struct Engine {
        queue: ID3D12CommandQueue,
        fence: ID3D12Fence,
        /// Lists, each with the fence's value behind its last use.
        lists: Vec<(Prelude, u64)>,
        /// Signalled last.
        value: u64,
    }

    // SAFETY: D3D12 objects (free-threaded), used under the lock.
    unsafe impl Send for Engine {}

    static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
    /// It could not be made: the CPU copies, as without the switch.
    static BROKEN: AtomicBool = AtomicBool::new(false);

    struct Fence(ID3D12Fence);
    // SAFETY: a fence is free-threaded.
    unsafe impl Send for Fence {}
    // SAFETY: as above.
    unsafe impl Sync for Fence {}

    /// The engine's fence, for [`wait`] without the lock.
    static FENCE: OnceLock<Fence> = OnceLock::new();
    /// The fence's value behind the last copies put on the queue, and a
    /// value it is known to have reached.
    static SENT: AtomicU64 = AtomicU64::new(0);
    static DONE: AtomicU64 = AtomicU64::new(0);

    fn make(host: &Host) -> windows::core::Result<Engine> {
        // SAFETY: plain object creation.
        unsafe {
            let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            name(&queue, || "victory: submissions' sends copied out of the CPU sides".into());
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Engine { queue, fence, lists: Vec::new(), value: 0 })
        }
    }

    fn list(host: &Host) -> windows::core::Result<Prelude> {
        // SAFETY: plain object creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok((allocator, list))
        }
    }

    /// Puts copies of `copies`' runs (of those `by_engine` says), out of the CPU sides of `dirty`, into
    /// `memory`'s twin in the card's memory on the copy queue, and signals
    /// its fence behind them: the value. `None` (nothing put on the queue)
    /// if the engine, the twin or a list could not be had.
    pub(super) fn copy(
        host: &Host,
        memory: &mut Memory,
        dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)],
        copies: &[Copy],
        by_engine: &[bool],
    ) -> Option<u64> {
        let cpu = || {
            DMA[5].fetch_add(1, Ordering::Relaxed);
            None
        };
        if BROKEN.load(Ordering::Relaxed) {
            return cpu();
        }
        let mut sides = Vec::with_capacity(copies.len());
        for (((shadow, _), copy), &mine) in dirty.iter().zip(copies).zip(by_engine) {
            if !mine || copy.runs.is_empty() {
                continue;
            }
            let Some((staging, ..)) = shadow.card_sides() else {
                return cpu();
            };
            sides.push((staging, copy));
        }
        if memory.card.is_none() {
            let Some(card) = host.uav_buffer(memory.size) else {
                return cpu();
            };
            name(&card, || "bytes a submission sends up, in the card's memory".into());
            memory.card = Some(card);
        }
        let card = memory.card.as_ref()?;
        let mut engine = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.is_none() {
            match make(host) {
                Ok(made) => {
                    // (Only the first is ever made.)
                    let _ = FENCE.set(Fence(made.fence.clone()));
                    *engine = Some(made);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "no copy queue for the sends (VICTORY_SEND_DMA): the CPU copies them");
                    BROKEN.store(true, Ordering::Relaxed);
                    return cpu();
                }
            }
        }
        let engine = engine.as_mut()?;
        // SAFETY: our fence.
        let done = unsafe { engine.fence.GetCompletedValue() };
        let free = engine.lists.iter().position(|l| l.1 <= done);
        let (allocator, list) = match free {
            Some(i) => engine.lists.swap_remove(i).0,
            None => match list(host) {
                Ok(made) => made,
                Err(_) => return cpu(),
            },
        };
        let mut bytes = 0u64;
        let mut runs = 0u64;
        // SAFETY: the list's last run finished (its value was reached);
        // live buffers (the submission's plan keeps the copies, and the
        // memory is given back when it has run), the ranges inside them.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                for (staging, copy) in &sides {
                    for &(a, to, n) in &copy.runs {
                        list.CopyBufferRegion(card, to, *staging, a as u64, n as u64);
                        bytes += n as u64;
                        runs += 1;
                    }
                }
                list.Close()
            })()
        };
        if recorded.is_err() {
            return cpu();
        }
        let value = engine.value + 1;
        // SAFETY: a closed list of ours; our fence.
        let sent = unsafe {
            list.cast::<ID3D12CommandList>()
                .map(|l| engine.queue.ExecuteCommandLists(&[Some(l)]))
                .and_then(|()| engine.queue.Signal(&engine.fence, value))
        };
        if let Err(e) = sent {
            // (The copies may be on the queue, and a value not signalled
            // would leave the drawing queue waiting.)
            fail(format_args!("the sends' copies could not be put on the copy queue ({e})"));
        }
        engine.value = value;
        engine.lists.push(((allocator, list), value));
        // After the signal is on the queue: a writer that sees it waits for
        // a value that comes.
        SENT.store(value, Ordering::Release);
        DMA[0].fetch_add(bytes, Ordering::Relaxed);
        DMA[1].fetch_add(runs, Ordering::Relaxed);
        DMA[2].fetch_add(1, Ordering::Relaxed);
        Some(value)
    }

    /// Returns when the fence has reached the value of the last copies put
    /// on the queue.
    pub(super) fn wait() {
        let sent = SENT.load(Ordering::Acquire);
        if sent <= DONE.load(Ordering::Acquire) {
            return;
        }
        let Some(fence) = FENCE.get() else {
            return;
        };
        // SAFETY: our fence.
        let done = unsafe { fence.0.GetCompletedValue() };
        if done >= sent {
            DONE.fetch_max(done, Ordering::AcqRel);
            return;
        }
        let began = std::time::Instant::now();
        // SAFETY: our fence; with no event the call returns when the value
        // is reached, which a copy queue with nothing to wait for does.
        if let Err(e) = unsafe { fence.0.SetEventOnCompletion(sent, HANDLE::default()) } {
            fail(format_args!("the sends' copies could not be waited for ({e})"));
        }
        DONE.fetch_max(sent, Ordering::AcqRel);
        DMA[3].fetch_add(1, Ordering::Relaxed);
        DMA[4].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    /// Has `queue` wait for the fence to reach `value`; with [`wait_skip`],
    /// nothing if it has already.
    ///
    /// # Safety
    /// `queue` is the host's drawing queue, and `sender::drain` was called
    /// (the wait stands where the next call on it lands).
    pub(super) unsafe fn queue_wait(queue: &ID3D12CommandQueue, value: u64) -> windows::core::Result<()> {
        let Some(fence) = FENCE.get() else {
            return Err(windows::core::Error::empty());
        };
        if wait_skip() {
            let done = if DONE.load(Ordering::Acquire) >= value {
                true
            } else {
                // SAFETY: our fence.
                let now = unsafe { fence.0.GetCompletedValue() };
                // (`u64::MAX`: the device is gone. Not kept as reached; the
                // wait is left out all the same, as it would not help.)
                if now != u64::MAX {
                    DONE.fetch_max(now, Ordering::AcqRel);
                }
                now >= value
            };
            if done {
                DMA[8].fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        }
        DMA[7].fetch_add(1, Ordering::Relaxed);
        // (The card's timeline names the wait behind the next batch; a wait
        // left out above is not one.)
        #[cfg(feature = "diagnostics")]
        crate::host::card_time::queue_waited();
        // SAFETY: the caller's; our fence.
        unsafe { queue.Wait(&fence.0, value) }
    }
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before"
    /// (`hashed`, by their place in `dirty`: as the plan found them, when
    /// the list is recorded later, `card_rec`) are left readable by compute
    /// shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)],
        looked: impl Fn(&Shadow) -> bool,
        hashed: impl Fn(usize) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for (i, ((shadow, _), copy)) in dirty.iter().zip(&self.copies).enumerate() {
            // With [`dma`] the engine's runs are in the card's memory by now
            // ([`Own::wait`]).
            let runs = match (self.copied, &self.memory.card, self.by_engine.get(i)) {
                (Some(_), Some(card), Some(true)) => card,
                _ => &self.memory.buffer,
            };
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, runs, from, n as u64) };
            }
            for &(a, chunk, from, n) in &copy.fused {
                // SAFETY: as above; the arena's memory is the memory's own
                // ([`fuse`]).
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.riders[chunk as usize].buffer, from, n as u64) };
            }
            let copied = !copy.runs.is_empty() || !copy.fused.is_empty();
            let mut state = (looked(shadow) || copied).then_some(dest);
            if copy.pairs.1 > 0 || copy.masked.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            if let Some(was) = state
                && hashed(i)
                && (copied || copy.pairs.1 > 0 || copy.masked.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            // The masked pages, after the pairs: other words of the same
            // copies, so no barrier between. (Biskwit/VIctory-reloaded
            // 649f5df.)
            // (Masked pages first: the pass is compiled at its first use,
            // and with VICTORY_UNDER_MASKS off there are none.)
            if self.copies.iter().any(|c| c.masked.1 > 0)
                && let Some(pass) = masked_pass(host)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.masked.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    // Sixteen groups a page.
                    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION / 16;
                    let (at, pages) = copy.masked;
                    let mut done = 0;
                    while done < pages {
                        let n = (pages - done).min(MOST);
                        let constants = [(at + u64::from(done) * MASKED) as u32, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(16 * n, 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// With [`dma`]: has the drawing queue wait for the copy engine's copies
    /// of the runs, ahead of the list [`Own::record`] recorded.
    ///
    /// # Safety
    /// `queue` is the host's drawing queue, and `sender::drain` was called.
    pub(super) unsafe fn wait(&self, queue: &ID3D12CommandQueue) -> windows::core::Result<()> {
        match self.copied {
            // SAFETY: the caller's.
            Some(value) => unsafe { engine::queue_wait(queue, value) },
            None => Ok(()),
        }
    }

    /// The ranges of the masked pages of copy `i` of `dirty`.
    pub(super) fn masked_spans(&self, i: usize) -> &[(usize, usize)] {
        self.masked.get(i).map_or(&[], Vec::as_slice)
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.settle();
        self.memory
    }

    /// The bytes are all in the memory when this returns
    /// ([`take_beside`]): called before anything reads the memory (the
    /// refresh check's looks, the card once the list that sends them is
    /// closed and goes to the queue) and before the CPU sides they came from
    /// can be written again (a later submission). At once without the switch
    /// or once waited for.
    pub(super) fn settle(&self) {
        let Some(beside) = &self.beside else {
            return;
        };
        let began = std::time::Instant::now();
        beside.join();
        STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        if self.moved.is_empty() {
            return;
        }
        let mut bytes = 0;
        let same = self.moved.iter().all(|&(src, dst, len)| {
            bytes += len as u64;
            // SAFETY: both sides of a copy of `take`, live and written by
            // nobody now (`settle`'s callers).
            unsafe { std::slice::from_raw_parts(src as *const u8, len) == std::slice::from_raw_parts(dst as *const u8, len) }
        });
        BESIDE_CHECK[0].fetch_add(1, Ordering::Relaxed);
        BESIDE_CHECK[1].fetch_add(bytes, Ordering::Relaxed);
        if !same {
            let n = BESIDE_CHECK[2].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(n, "a submission's own bytes, copied beside, are not the bytes they came from when waited for (VICTORY_SEND_TAKE_BESIDE_CHECK)");
            }
        }
        let compared = BESIDE_CHECK[0].load(Ordering::Relaxed);
        if compared.is_power_of_two() || compared.is_multiple_of(4096) {
            tracing::info!(
                "submissions' own bytes copied beside (VICTORY_SEND_TAKE_BESIDE_CHECK), since the start: {compared} takes compared when waited for, \
                 {} MB, {} that differed (must be 0)",
                BESIDE_CHECK[1].load(Ordering::Relaxed) >> 20,
                BESIDE_CHECK[2].load(Ordering::Relaxed)
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FUSED_PIECES, RUNS_AT_A_TIME, covered, plan_before, plan_one_pass};

    /// A run is taken from the arena only where notes hold every byte of
    /// it, and each byte from where its note put it.
    #[test]
    fn a_run_is_covered_by_its_notes_or_not_at_all() {
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize
        };
        for _ in 0..400 {
            // Notes in order and apart; some follow one another, in the
            // arena too.
            let (mut notes, mut at, mut there) = (Vec::new(), random() % 50, 0u64);
            for _ in 0..random() % 12 {
                let len = 1 + random() % 300;
                let chunk = (random() % 3 == 0) as u32;
                notes.push((at, at + len, chunk, there));
                there += if random() % 2 == 0 { len as u64 } else { len as u64 + 16 };
                at += len + if random() % 2 == 0 { 0 } else { random() % 40 };
            }
            let where_is = |byte: usize| notes.iter().find(|n| n.0 <= byte && byte < n.1).map(|n| (n.2, n.3 + (byte - n.0) as u64));
            for _ in 0..20 {
                let a = random() % (at + 10);
                let b = a + 1 + random() % 400;
                let every = (a..b).all(|x| where_is(x).is_some());
                match covered(&notes, a, b, FUSED_PIECES) {
                    Some(pieces) => {
                        assert!(every && pieces.len() <= FUSED_PIECES);
                        let mut next = a;
                        for (from, chunk, offset, len) in pieces {
                            assert_eq!(from, next);
                            for k in 0..len {
                                assert_eq!(where_is(from + k), Some((chunk, offset + k as u64)));
                            }
                            next += len;
                        }
                        assert_eq!(next, b);
                    }
                    None => {
                        let pieces = (a..b).filter(|&x| x == a || where_is(x).zip(where_is(x - 1)).is_none_or(|(p, q)| p.0 != q.0 || p.1 != q.1 + 1)).count();
                        assert!(!every || pieces > FUSED_PIECES);
                    }
                }
            }
        }
    }

    /// A thin copy's run (`crate::shadow::card_thin_on`) is taken from the
    /// arena in as many pieces as its notes make: a refresh in parts on the
    /// helpers notes each part where the arena had room for it.
    #[test]
    fn a_thin_copys_run_takes_every_piece_its_notes_make() {
        // 40 parts of 256 KiB, each noted in the arena out of order.
        const PART: usize = 256 << 10;
        let notes: Vec<(usize, usize, u32, u64)> =
            (0..40).map(|i| (i * PART, (i + 1) * PART, (i % 3) as u32, ((39 - i) * PART) as u64)).collect();
        assert!(covered(&notes, 0, 40 * PART, FUSED_PIECES).is_none());
        let pieces = covered(&notes, 100, 40 * PART - 100, usize::MAX).expect("covered");
        assert_eq!(pieces.len(), 40);
        assert_eq!(pieces[0], (100, 0, (39 * PART + 100) as u64, PART - 100));
        assert_eq!(pieces.iter().map(|p| p.3).sum::<usize>(), 40 * PART - 200);
        // A byte no note holds: not covered, however many pieces may be had.
        let mut gap = notes.clone();
        gap[7].1 -= 1;
        assert!(covered(&gap, 0, 40 * PART, usize::MAX).is_none());
    }

    /// Copies' ranges, in order and apart, of every kind: runs of some
    /// words, runs of bytes, long runs; copies with none of some kind, and
    /// with more ranges than a piece of work holds.
    fn copies(seed: u32) -> Vec<((), crate::shadow::DirtyRanges)> {
        let mut seed = seed;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize
        };
        let mut all = Vec::new();
        for c in 0..12 {
            let count = match c % 6 {
                0 => 0,
                1 => 1,
                2 => RUNS_AT_A_TIME,
                3 => RUNS_AT_A_TIME + 1,
                4 => 3 * RUNS_AT_A_TIME + random() % 100,
                _ => random() % 500,
            };
            let mut at = random() % 64;
            let mut ranges = Vec::with_capacity(count);
            for _ in 0..count {
                let len = match (c, random() % 8) {
                    (6, _) => 4 * (1 + random() % 64),
                    (7, _) => 257 + random() % 5000,
                    (_, 0..=4) => 4 * (1 + random() % 64),
                    (_, 5) => 1 + random() % 300,
                    _ => 257 + random() % 70_000,
                };
                if random() % 2 == 0 {
                    at = at.next_multiple_of(4);
                }
                ranges.push((at, at + len));
                at += len + 1 + random() % 300;
            }
            all.push(((), std::sync::Arc::new(ranges)));
        }
        all
    }

    /// The one walk lays the sends out where the walks before did: the same
    /// runs at the same offsets, the same pairs, the same pieces of work.
    #[test]
    fn one_pass_lays_out_the_same() {
        for seed in 0..40 {
            let dirty = copies(seed);
            let (before, one) = (plan_before(&dirty), plan_one_pass(&dirty));
            assert!(before.work.len() > 3 && before.runs > 0 && before.words > 0, "seed {seed}");
            assert_eq!(before, one, "seed {seed}");
        }
        assert_eq!(plan_before::<()>(&[]), plan_one_pass::<()>(&[]));
        let nothing = [((), crate::shadow::DirtyRanges::default()), ((), crate::shadow::DirtyRanges::default())];
        assert_eq!(plan_one_pass(&nothing).size, 0);
        assert_eq!(plan_before(&nothing), plan_one_pass(&nothing));
    }
}
