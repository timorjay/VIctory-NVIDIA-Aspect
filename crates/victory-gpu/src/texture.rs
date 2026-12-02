//! Texture contents the title writes itself (decision 0007, "Texture
//! memory"): streamed pages, layout-library copies, movie frames, glyph
//! atlases. Such a texture lives in console memory in its tiled layout;
//! before a submission samples its host copy, the memory is detiled into a
//! staging buffer when its content changed, and the staging buffer is
//! copied into the host texture.
//!
//! "Changed" means a page of the memory was written since the last detiling
//! ([`crate::watch`]), in write-watched memory; in physical-page views,
//! which cannot be watched, a content hash of the whole memory at every
//! submission that samples it.
//!
//! shortcut: a change detiles the whole texture, not the pages written
//! (`VICTORY_TEXTURE_PARTIAL`, off by default: only the blocks the written
//! pages of write-watched memory touch, [`partial`]).
//! Only textures read through descriptor tables are brought up to date
//! (directly indexed views are not known per draw); plane 0 is uploaded
//! (every mip and array slice), depth and stencil planes are not.

pub(crate) mod ahead;
pub(crate) mod card;
mod behind;
// The title's textures in use by where their memory starts (VICTORY_STREAM_BOUND).
pub(crate) mod live;
mod quick;
mod residency;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{HostList, host};
use crate::object::This;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// A texture's upload state: the staging buffer laid out as the host
/// texture's subresources, and what was last detiled.
pub(crate) struct Staging {
    /// The staging buffer's memory, while it has some ([`Staging::room`]):
    /// let go once the host texture holds its bytes and the title has not
    /// changed them for a while ([`let_go_idle`]), and taken again by the
    /// next detiling.
    room: Mutex<Option<Arc<StagingMemory>>>,
    /// Its bytes.
    #[cfg(feature = "diagnostics")]
    size: u64,
    /// When it was last detiled (`crate::host::moment`).
    detiled_at: std::sync::atomic::AtomicU64,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    layout: victory_formats::texture::Layout,
    /// Mips per array slice, of the title's texture.
    mips: u32,
    /// The first of them that is read and uploaded
    /// (`crate::resource::held_only`), the one the host copy begins at, and
    /// the bytes of title memory read.
    first: u32,
    level0: u32,
    read: usize,
    /// Which host copy it uploads into, and what that is told to hold.
    serial: u64,
    holds: Arc<crate::resource::Holds>,
    /// A placed 2D texture of several levels whose views follow the levels
    /// mapped (`crate::resource::show_mapped`), and the first level found
    /// all mapped at the last detiling (`u32::MAX`: none, or not asked).
    follow_mapped_mips: bool,
    mapped_mip: std::sync::atomic::AtomicU32,
    /// Made by the pass over textures picked by index, for one upload
    /// ([`once`]): read when the list is submitted, and never looked at again.
    once: std::sync::atomic::AtomicBool,
    /// The staging buffer's bytes (counted in `STAGED` while it lives).
    bytes: u64,
    memory: *const u8,
    /// Whether the guard may stand for a hash of this texture (LOCAL,
    /// fxceless #489): not for a video's picture planes, which the decoder
    /// writes through another view of the same pages.
    guard_view: bool,
    last: Mutex<Last>,
    /// Whether the staging buffer was detiled since a submitted list last
    /// uploaded it, and whether one has uploaded it at all: a list records
    /// the upload only then. (Every list that sampled a title texture
    /// uploaded all of it again, changed or not: 5,411 subresource copies
    /// of 1,120 textures in one frame of run 18.)
    dirty: std::sync::atomic::AtomicBool,
    uploaded: std::sync::atomic::AtomicBool,
    /// When a list last recorded a use of it (`crate::host::moment`).
    used: std::sync::atomic::AtomicU64,
    /// How many times it was detiled into, whole or in part ([`partial`]).
    fills: std::sync::atomic::AtomicU64,
    /// How many bytes of the texture's memory were mapped when a list last
    /// recorded an upload of it ([`fill_unlocked`]; 0: not asked).
    expected: std::sync::atomic::AtomicU64,
    /// Levels on demand (`crate::tiles`): the texture's host copy was made
    /// without memory of its own when the staging buffer was made.
    on_demand: bool,
    /// For such a texture: the levels that were the title's at the last
    /// detiling (a bit a level; the staging buffer holds zeros for the
    /// others), and what that was judged by ([`Staging::judgement`]).
    detiled: std::sync::atomic::AtomicU32,
    judged: [std::sync::atomic::AtomicU64; 2],
    /// For such a texture: when an upload last left a held level without
    /// tiles (`crate::host::moment`, never 0; 0: none did). The upload is
    /// recorded again about a second later if the card has room by then
    /// ([`upload`]).
    waiting: std::sync::atomic::AtomicU64,
    /// Detiled on the card ([`card`]): the staging buffer holds the
    /// title's bytes as they lie, and the list's shader detiles them.
    card: Option<card::Card>,
    /// Whether `VICTORY_CARD_DETILE` was on when it was made.
    card_asked: bool,
}

/// A staging buffer's memory: a buffer of its own, or a piece of a block of
/// the pool ([`crate::pool::staging`]), mapped.
pub(crate) struct StagingMemory {
    /// A buffer of its own, or the block `_piece` is part of.
    buffer: ID3D12Resource,
    /// Where in `buffer` it begins (the footprints count from there).
    base: u64,
    /// Back in the pool when this goes.
    _piece: Option<crate::pool::StagingPiece>,
    data: *mut u8,
    bytes: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its persistent mapping, written
// under the staging's lock of what it last detiled.
unsafe impl Send for StagingMemory {}
// SAFETY: as above.
unsafe impl Sync for StagingMemory {}

impl StagingMemory {
    /// `bytes` of staging memory: a piece of the pool's, or a buffer;
    /// with `write_back` ([`wb_staging`]) a buffer in cached system memory,
    /// or the upload heap if none can be had.
    fn new(bytes: u64, write_back: bool) -> Option<StagingMemory> {
        let host = host()?;
        let pooled = if write_back { None } else { crate::pool::staging(host, bytes) };
        let (piece, buffer, base, data) = match pooled {
            Some((piece, buffer, base, data)) => (Some(piece), buffer, base, data),
            None => {
                let shared = write_back.then(|| host.shared_buffer(bytes)).flatten();
                if shared.is_some() {
                    switched(7, 1);
                }
                let (buffer, data) = match shared {
                    Some(made) => made,
                    None => host.upload_buffer(bytes)?,
                };
                crate::host::name(&buffer, || format!("staging of a texture, {bytes:#x} bytes"));
                (None, buffer, 0, data)
            }
        };
        STAGED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        STAGED[1].fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        Some(StagingMemory { buffer, base, _piece: piece, data, bytes })
    }
}

impl Drop for StagingMemory {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        STAGED[0].fetch_sub(1, Relaxed);
        STAGED[1].fetch_sub(self.bytes, Relaxed);
    }
}

/// What a texture's staging buffer holds: the hash of the memory detiled
/// (memory not watched), or the write-watch asking it was detiled after.
#[derive(Default)]
struct Last {
    hash: Option<Digest>,
    asked: u64,
    /// The frame a partly mapped texture was last read in.
    partial: Option<u64>,
    /// Until this frame a guarded texture is hashed at every check: its
    /// first checks (unless `VICTORY_TEXTURE_START_HOT=0`, [`first_hot_until`]),
    /// and after the hash found a change the guard had not seen
    /// ([`hot_textures`]). 0: not checked under the guard yet.
    hot_until: u64,
    /// The frame (+1) whose turn hash it had ([`turn_once`]); 0: none.
    turn_hashed: u64,
    /// Its turns' interval doubled this many times by turns that found
    /// nothing ([`turn_every`]); 0 again when one finds a change.
    turn_backoff: u8,
    /// [`cool`]: the frame since which its hashes found no change the
    /// guard did not see (the frame it turned hot), and the frame (+1) of
    /// its once-a-frame hash while it is hot and cooled; 0: none.
    still_since: u64,
    cool_hashed: u64,
    /// [`blind_once`]: the frame (+1) of its last blind hash that found no
    /// change; 0: none (and again when one finds a change).
    blind_still: u64,
    /// [`skip_hash`]: its hashes in a row that found a change, the checks
    /// that detiled without a hash since the last hash, and whether the
    /// staging buffer holds bytes detiled after `hash` was taken.
    changed_run: u32,
    skipped: u32,
    unhashed: bool,
    /// Its turn hash taken behind ([`behind`]).
    behind: behind::Behind,
    /// [`partial`]: the write-watch asking after which the staging buffer
    /// was last detiled from write-watched memory, and its [`Staging::fills`]
    /// then; (0, 0): never.
    watched: (u64, u64),
}

/// Whether [`digest`] is the XXH3-style one ([`quick::digest_wide`]:
/// 1.2-2.3x faster here, research report 18; `VICTORY_TEXTURE_XXH=1`, off by
/// default).
///
/// Read once, not by `VICTORY_AB`: a digest is only ever compared with one
/// taken before it in the same run (the staging buffer's `Last::hash`, the
/// host copy's `holds`, a slot's `fingerprint`), and a change of kind while
/// the title runs would make every texture look changed once (a detiling and
/// an upload each, and those the guard had not seen turned hot for 1,024
/// frames). Compare two runs instead. Nothing keeps a digest past the run.
/// Said once in the log at the first digest (diagnostics): the texture
/// checks' line names it only when another texture switch did something.
fn wide_digest() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_TEXTURE_XXH").is_some_and(|v| v != "0");
        #[cfg(feature = "diagnostics")]
        tracing::info!(on, "texture digests: the XXH3-style one (VICTORY_TEXTURE_XXH) if on, else the old one");
        on
    })
}

/// Whether [`digest`] is the one of AES rounds ([`digest_aes`]:
/// `VICTORY_DIGEST_AES=1`, off by default), where the processor has AES-NI
/// (asked of it at run time; without, the folded one, as before). The
/// XXH3-style one ([`wide_digest`]) goes first where both are asked for.
///
/// Read once, not by `VICTORY_AB`, for the reason [`wide_digest`] gives: a
/// change of kind while the title runs would make every texture look
/// changed once. Compare two runs instead.
///
/// Source: another fork (by bobcatchris), where
/// it replaced the folded digest outright: 2.9 to 5.9 times as fast on a
/// Ryzen 7 7800X3D (139 GB/s on 16 KiB to 70 GB/s on 256 MiB, against 23.5
/// GB/s at every size).
fn aes_digest() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var_os("VICTORY_DIGEST_AES").is_some_and(|v| v != "0");
        let on = asked && aes_ni();
        #[cfg(feature = "diagnostics")]
        if asked {
            tracing::info!(on, "texture digests: AES rounds (VICTORY_DIGEST_AES) if the processor has AES-NI");
        }
        on
    })
}

/// Whether the processor has AES-NI ([`digest_aes`]).
#[cfg(target_arch = "x86_64")]
fn aes_ni() -> bool {
    std::arch::is_x86_feature_detected!("aes")
}

/// Whether the processor has AES-NI: not an x86-64 one.
#[cfg(not(target_arch = "x86_64"))]
fn aes_ni() -> bool {
    false
}

/// Whether a hot texture ([`hot_textures`]) is hashed once a frame instead
/// of at every check, once its hashes found no change the guard did not see
/// for [`cool_frames`] frames (`VICTORY_TEXTURE_COOL=1`; off by default; also
/// by `VICTORY_AB`). A change found makes it hot at every check again.
///
/// A texture caught changing unseen is hashed at every check (every
/// submission that samples it, some 28 a frame) for 1,024 frames, about 50 s,
/// even when it never changes again; every texture is so for its first 64
/// frames. PPSSPP backed off exponentially ("Exponential backoff up to 512
/// frames", v1.10.3 `TextureCacheCommon.cpp`, trust regained after 1,000
/// frames) and now hashes at most once between two of the guest's syncs (PR
/// 21808: hashed bytes "often less than half or a third"); Vita3K at most
/// once per `hash_generation` (research report 18).
///
/// It never falls back to the eighth-frame turn within the hot window: a
/// video's ring slots changed further apart than 64 frames, and with a
/// 64-frame window they showed older pictures again (wt5 r_fps2). Once a
/// frame, a change made after the frame's first check of the texture is
/// seen at the next frame's: at most a frame late, and only for a texture
/// that held still for [`cool_frames`] frames before. To check in the title: the boot logo and intro videos, and a
/// loading animation (fx-flicker run 1441), with `VICTORY_AB` cycling it.
fn cool() -> bool {
    crate::asked!("VICTORY_TEXTURE_COOL")
}

/// Whether a guarded texture the guard saw no write to is blind-hashed at
/// most once a frame while that hash finds no change
/// (`VICTORY_TEXTURE_BLIND_ONCE=1`; off by default; also by `VICTORY_AB`):
/// once a blind hash (hot, or on its turn) found it as it was, its later
/// checks that frame pass over it, unless the guard sees a write or a look
/// behind found a change ([`behind`]). A change found clears the mark, so a
/// texture that is changing is still hashed at every check.
///
/// A hot texture used in several submissions a frame (some 28) was hashed
/// at each. Here the turns are once a frame already ([`turn_once`], on), and
/// a hot texture is once a frame after [`cool_frames`] still frames with
/// [`cool`] (off); this takes the hot ones from their first still hash, and
/// keeps hashing them at every check while they change. A change made after
/// the frame's still hash is seen at the next frame's first check: at most a
/// frame late. Counted on the frame line (diagnostics). To check in the
/// title with `VICTORY_AB` cycling it: the boot logo and intro videos, a
/// loading animation.
///
/// Source: readmet3xt-lab/foxhound 3ec2d19 by leixner (`blind_frame`,
/// `should_blind_hash`).
fn blind_once() -> bool {
    crate::asked!("VICTORY_TEXTURE_BLIND_ONCE")
}

/// [`blind_once`]: whether a check in `frame` passes over a texture: the
/// guard saw no write to it (`unwritten`), no look behind found a change
/// (`found`), and its blind hash this frame found none (`blind_still`).
fn blind_still_this_frame(unwritten: bool, found: bool, blind_still: u64, frame: u64) -> bool {
    unwritten && !found && blind_still != 0 && blind_still == frame.wrapping_add(1)
}

/// [`cool`]: frames without a change before a hot texture is cooled
/// (`VICTORY_TEXTURE_COOL_FRAMES`, 16).
fn cool_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_TEXTURE_COOL_FRAMES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16))
}

/// Whether a guarded texture is detiled without a hash first when a change
/// is near-certain (`VICTORY_TEXTURE_SKIP_HASH=1`; off by default; also by
/// `VICTORY_AB`): the guard saw a write to it, or its last
/// [`SKIP_AFTER`] hashes all found it changed (then one check in
/// [`SKIP_EVERY`] + 1 still hashes, to see whether it still changes).
///
/// Such a texture was read twice, a hash of all of it and then its
/// detiling: PCSX2 ("unswizzling is faster than hashing",
/// `GSTextureCache.cpp`) and PPSSPP (a video texture "is new every frame by
/// definition, so hashing it only confirms what the VIDEO flag already
/// said": `skipHash`, PR 21808) do not hash such textures. The cost: a write
/// that left the bytes as they were is detiled and uploaded all the same,
/// and the hash after a detiling without one detiles again (what it would
/// compare with is not known). A texture skipped as a changer stays hot
/// ([`hot_textures`]). The bytes the card sees are those of the memory at
/// the check either way.
fn skip_hash() -> bool {
    crate::asked!("VICTORY_TEXTURE_SKIP_HASH")
}

/// [`skip_hash`]: hashes in a row that found a change before checks go
/// without, and how many go without between two hashes.
const SKIP_AFTER: u32 = 4;
const SKIP_EVERY: u32 = 7;

/// Whether a large texture's detiling is cut into pieces the helper threads
/// take (`VICTORY_TEXTURE_PIECES=1`; off by default; also by `VICTORY_AB`):
/// each subresource of a texture of [`PIECES_FROM`] bytes or more, and the
/// large ones in bands of rows of about [`PIECE`] bytes, through
/// `crate::shadow::wide_each`.
///
/// A texture's refresh is one job of the submission's refreshes, and the
/// submitting thread waits at the join for the longest: a 16 MB texture
/// detiled on one thread is 2-4 ms (research report 08). Victory-Blueyes
/// 32b536f3f25c (`VICTORY_REFRESH_PIECES`: big textures "detiled on the
/// threads beside", per subresource from 2 MiB) and 105305a4c8f0
/// (`VICTORY_WIDE_PIECES`) cut such jobs; they measured 7.6 ms a frame of the
/// submitting thread waiting for helpers, the longest job of a group 527 us
/// at p90, and published no figure after. The same bytes land in the same
/// places. Only with `VICTORY_WIDE_OWN` on (the default): the waiting caller
/// then runs its own jobs only, so it takes no other texture's refresh in
/// the middle of its own (Victory-Blueyes caada68: "RefCell already
/// borrowed"); not to be cycled by `VICTORY_AB` together with
/// `VICTORY_WIDE_OWN`.
fn pieces() -> bool {
    crate::asked!("VICTORY_TEXTURE_PIECES") && crate::toggled!("VICTORY_WIDE_OWN")
}

/// [`pieces`]: the smallest texture cut, and about the bytes of a band.
const PIECES_FROM: u64 = 2 << 20;
const PIECE: usize = 1 << 20;

/// Whether a write-watched texture of which some pages were written is
/// detiled only where they lie (`VICTORY_TEXTURE_PARTIAL=1`; off by default;
/// also by `VICTORY_AB`): the elements of the layout blocks (linear: rows)
/// the written 64 KiB pages touch, over the staging buffer that holds the
/// last detiling (`victory_formats::texture::Layout::detile_part`), and only
/// those pages read. "shortcut: a change detiles the whole texture, not the
/// pages written" (this file's head): a texture of which k of B blocks were
/// written is read, detiled and uploaded whole. PCSX2's partial preloading
/// (`m_valid` block bits) and Citra/Azahar's `invalid_regions` are the
/// precedent (research reports 08 and 18).
///
/// Only after a detiling of the same texture from write-watched memory at
/// the asking before (nothing else detiled into the staging buffer since),
/// and not for levels on demand (which levels are the title's is judged at
/// each detiling). The layouts it covers are those detiled at all here (no
/// XOR modes); the test in victory-formats compares it with a whole detiling
/// byte for byte for each. The upload is still of every subresource. To
/// check in the title: `VICTORY_REFRESH_CHECK=1` and captures of a streaming
/// scene with it cycled.
fn partial() -> bool {
    crate::asked!("VICTORY_TEXTURE_PARTIAL")
}

/// Whether a texture whose row of layout blocks is wider than 512 KiB (a
/// 4096-wide texture of 64 KiB blocks: about 2 MB) is detiled a band of
/// about 256 KiB of block columns at a time over the rows of a block,
/// instead of a whole row at a time, which let a block's cache lines go
/// before the next row came back to them (`VICTORY_DETILE_BANDS=1`; off by
/// default; also by `VICTORY_AB`, from the next texture detiled).
/// `victory_formats::texture::Layout::walk_bands`; the bytes are the same
/// either way (its test compares both orders over many layouts). 1.1-2.4x
/// the detiling's speed on 4096-square layouts in the source
/// (trustno1-coder/VIctory-NVIDIA PR #4545).
fn detile_bands() -> bool {
    crate::asked!("VICTORY_DETILE_BANDS")
}

/// Whether a new staging buffer lies in CPU write-back memory (the shared
/// buffers' custom heap, `D3D12_CPU_PAGE_PROPERTY_WRITE_BACK`,
/// `D3D12_MEMORY_POOL_L0`) instead of the upload heap, which is
/// write-combined (`VICTORY_TEXTURE_WB_STAGING=1`; off by default; also by
/// `VICTORY_AB`, for staging buffers made from then on).
///
/// The detiling writes the staging buffer in small runs, out of order; into
/// write-combined memory such writes were measured at about 4.1 GB/s whatever
/// the threads (naixue2233), against about 15 GB/s detiling into plain
/// memory here (research report 08, item C). The card reads either over the
/// bus; from write-back memory its reads are snooped, which may make the
/// copies a little slower. Each such buffer is a committed one of its own
/// (not a piece of a pooled block). To measure first: `cold_texture_costs`
/// below.
fn wb_staging() -> bool {
    crate::asked!("VICTORY_TEXTURE_WB_STAGING")
}

/// Whether a write-watched texture all of whose memory is mapped is detiled
/// from title memory in place, under the remap lock as the guarded
/// textures are, instead of from a copy the kernel makes of it first
/// (on by default, `VICTORY_TEXTURE_IN_PLACE_READ=0` off; also by `VICTORY_AB`):
/// one full copy of the texture less (about 0.07-0.1 ms a megabyte, research
/// report 08, item D). The copy stands unmapped pages; `committed` asks for up
/// to 256 pages at a time now, so the check costs little. Title writes during
/// the detiling are torn the same way either way, and the write watch reports
/// them at the next asking.
fn in_place_read() -> bool {
    crate::toggled!("VICTORY_TEXTURE_IN_PLACE_READ")
}

/// Since the last frame line, of the switches above: checks that detiled
/// without a hash ([`skip_hash`]), checks of hot textures passed over
/// ([`cool`]), partial detilings ([`partial`]) and the bytes of title
/// memory they read, textures cut into pieces ([`pieces`]) and their pieces,
/// write-watched textures read in place ([`in_place_read`]), staging buffers
/// made in write-back memory ([`wb_staging`]).
static SWITCHED: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

fn switched(slot: usize, n: u64) {
    SWITCHED[slot].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// Diagnostics: checks [`blind_once`] passed over since the last frame line.
#[cfg(feature = "diagnostics")]
static BLIND_ONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For the frame line (`crate::host::split_line`): what the texture switches
/// above did since the last line, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let n: [u64; 8] = std::array::from_fn(|i| SWITCHED[i].swap(0, Relaxed));
    let behind = behind::line(frames);
    let blind_once_skipped = BLIND_ONCE.swap(0, Relaxed);
    if blind_once_skipped > 0 {
        tracing::info!(
            per_frame = format_args!("{:.1}", blind_once_skipped as f64 / frames.max(1e-9)),
            on = blind_once(),
            "guarded texture checks passed over: their blind hash this frame found no change (VICTORY_TEXTURE_BLIND_ONCE)"
        );
    }
    if n.iter().all(|&n| n == 0) && behind.is_none() {
        return;
    }
    let f = |i: usize| n[i] as f64 / frames.max(1e-9);
    let on = |b: bool| if b { "on" } else { "off" };
    tracing::info!(
        "texture checks per frame: {:.1} detiled without a hash (VICTORY_TEXTURE_SKIP_HASH is {}), {:.1} of hot textures          passed over (VICTORY_TEXTURE_COOL is {}), {:.1} detiled in part reading {:.2} MB (VICTORY_TEXTURE_PARTIAL is {}), {:.2}          cut into {:.1} pieces (VICTORY_TEXTURE_PIECES is {}), {:.1} write-watched read in place (VICTORY_TEXTURE_IN_PLACE_READ          is {}), {:.2} staging buffers made in write-back memory (VICTORY_TEXTURE_WB_STAGING is {}); VICTORY_TEXTURE_XXH is {}{}{}",
        f(0),
        on(skip_hash()),
        f(1),
        on(cool()),
        f(2),
        f(3) / 1e6,
        on(partial()),
        f(4),
        f(5),
        on(pieces()),
        f(6),
        on(in_place_read()),
        f(7),
        on(wb_staging()),
        on(wide_digest()),
        if behind.is_some() { "; " } else { "" },
        behind.unwrap_or_default(),
    );
}

/// How many frames apart a guarded texture the guard saw no write to is
/// hashed, by turns (`VICTORY_TEXTURE_HASH_EVERY`, 8; with `VICTORY_AB`
/// naming it, 64 or the variable's value, and 8 while the title runs).
///
/// The hash finds what the guard cannot see: a write to the same pages
/// through another view. Every 8th frame such a change shows within 8
/// frames; every 64th, within 64 (about 3 s at 20 fps). VIctory-lap went to
/// 64 (hashed bytes 37 -> 4 MB a frame, 20.7 -> 21.0-21.9 fps); here
/// [`turn_once`] already cut the turn hashes to about 7.5 MB a frame, so less
/// is to be had (research 2026-11-28, `docs/cpu-research.md`).
fn hash_every() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("VICTORY_TEXTURE_HASH_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).max(1)
    });
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_TEXTURE_HASH_EVERY") {
        return match (on, every) {
            (false, _) => 8,
            (true, 8) => 64,
            (true, every) => every,
        };
    }
    every
}

impl Last {
    /// Forgets what was detiled: the next check reads and detiles the
    /// texture whatever the write watch or its hash say.
    fn forget(&mut self) {
        self.hash = None;
        self.asked = 0;
    }
}

/// The longest interval of a guarded texture's turns, in frames
/// (`VICTORY_TEXTURE_TURN_MAX`, 64 unless said; 8, the shortest
/// [`hash_every`], as before; with `VICTORY_AB` naming it, the value (64
/// unless said) while on and 8 while off).
///
/// Measured here (RTX 5070, in turns of 23 s, 30 Nov): -0.38 +- 0.60 ms of
/// frame, texture refreshes -0.58 ms, the submitting thread's waits behind
/// -1.05 ms, CPU -16.6 ms a frame over all threads; another fork's
/// own form of it (`TEXTURE_HASH_BACKOFF`) measured -1.67 and
/// -0.76 ms with no texture late on a recorded tour.
///
/// A turn hashes the whole texture to find a write the guard cannot see
/// (through another view of its pages). Elsewhere those turns read about
/// 30 MB a frame in the world and found no change in a whole run; backed
/// off up to 64 frames, 5 textures (4 MB) a frame were left and texture
/// refreshes took 3-5 ms a frame over all threads instead of 11-15 (RTX
/// 4070, Ryzen 5 5600X; readmet3xt-lab/foxhound PR 83 by mgrein, part 4's
/// #3). So each turn that finds nothing doubles its texture's interval, up
/// to this; a change found puts it back to every [`hash_every`] frames (and
/// makes it hot, [`Staging::found_blind`]). Unlike a longer
/// `VICTORY_TEXTURE_HASH_EVERY` for all, a texture that changes that way
/// keeps being looked at often; one quiet for a while is caught up to this
/// many frames late, once.
fn turn_max() -> u64 {
    static MAX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let max = *MAX.get_or_init(|| {
        std::env::var("VICTORY_TEXTURE_TURN_MAX").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64).clamp(1, 1024)
    });
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_TEXTURE_TURN_MAX") {
        return if on { max } else { 8 };
    }
    max
}

/// The interval in frames of a texture's turns after `backoff` doublings
/// ([`turn_max`]); never under [`hash_every`].
fn turn_every(backoff: u8) -> u64 {
    let every = hash_every();
    every.checked_shl(u32::from(backoff)).unwrap_or(u64::MAX).min(turn_max()).max(every)
}

/// The doublings after a turn that found nothing: one more while that
/// lengthens the interval.
fn turn_backed_off(backoff: u8) -> u8 {
    if turn_every(backoff) < turn_max() { backoff.saturating_add(1) } else { backoff }
}

#[cfg(test)]
mod turn_tests {
    /// A texture's turns back off while they find nothing ([`super::turn_max`]):
    /// every 8th frame first, doubled per turn up to the cap, and with the
    /// cap at 8 (the default) as before. Taken by the address, so textures
    /// take turns.
    #[test]
    fn turns_back_off_while_nothing_changes() {
        let every = |backoff: u8, max: u64| super::hash_every().checked_shl(u32::from(backoff)).unwrap_or(u64::MAX).min(max).max(super::hash_every());
        assert_eq!(super::hash_every(), 8);
        assert_eq!([0, 1, 2, 3, 4].map(|b| every(b, 64)), [8, 16, 32, 64, 64]);
        assert_eq!([0, 1, 9].map(|b| every(b, 8)), [8, 8, 8]);
        assert_eq!(every(200, 1024), 1024, "no overflow");
        // With the default cap of 64: every 8th frame first, doubled up to 64.
        assert_eq!(super::turn_max(), 64);
        assert_eq!(super::turn_every(0), 8);
        assert_eq!(super::turn_every(3), 64);
        assert_eq!(super::turn_every(5), 64);
        assert_eq!(super::turn_backed_off(3), 3, "no doubling past the cap");
        // Every 8th frame by the address, every 64th once backed off.
        let at = 5usize << 16;
        let due = |frame: u64, n: u64| frame.wrapping_add((at >> 16) as u64).is_multiple_of(n);
        assert_eq!((0..64).filter(|&f| due(f, every(0, 64))).count(), 8);
        assert_eq!((0..64).filter(|&f| due(f, every(3, 64))).count(), 1);
    }

    /// [`super::blind_once`]: a texture whose blind hash in frame 10 found no
    /// change (marked 11) is passed over for the rest of frame 10 only, not
    /// after a write the guard saw or a change a look behind found, and not
    /// when nothing was marked (0) or a change cleared the mark.
    #[test]
    fn a_still_blind_hash_holds_for_the_rest_of_its_frame() {
        use super::blind_still_this_frame as still;
        assert!(still(true, false, 11, 10));
        assert!(!still(true, false, 11, 11), "the next frame hashes again");
        assert!(!still(true, false, 11, 9));
        assert!(!still(false, false, 11, 10), "a seen write is hashed");
        assert!(!still(true, true, 11, 10), "a look behind found a change");
        assert!(!still(true, false, 0, 10), "nothing marked");
        assert!(!still(true, false, 0, u64::MAX), "no frame wraps onto the empty mark");
    }
}

/// Whether a guarded texture the guard saw no write to is hashed on its turn
/// once that frame, not at every refresh of it that frame
/// (`VICTORY_TURN_ONCE=0`: at every one, as before; also by `VICTORY_AB`).
/// All 34-42 MB hashed a frame in the world were such turns (list review
/// T-0); a texture is refreshed several times a frame. Writes the guard sees
/// are hashed at once as before; a change it cannot see is still found on
/// its turn frame, at its first refresh then.
fn turn_once() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_TURN_ONCE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TURN_ONCE").is_none_or(|v| v != "0"))
}

/// Frames a guarded texture is hashed at every check from its first check
/// ([`start_hot`]), and after the hash found a change the guard did not see.
const HOT_FRAMES: u64 = 64;

/// Whether a texture starts hot ([`hot_textures`]): hashed at every check
/// for its first [`HOT_FRAMES`] frames under the guard, for the ones the
/// title writes through another view from the start (the six-star screen of
/// the first seconds). `VICTORY_TEXTURE_START_HOT=0`: a new texture starts
/// cold, hashed on its turn like any other, until the hash finds it changed
/// unseen (then hot as before, video textures [`blind_hot_frames`] long).
/// With `VICTORY_AB` naming it, on and off while the title runs; decided at
/// a texture's first check. From trustno1-coder/VIctory-NVIDIA PR #4509
/// (Paul Hachmang): there a hot start for every new texture took the
/// texture pass from 4.5 ms to 41 ms a frame in the 5 s after the world's
/// load, and the six-star screen still played right without it.
fn start_hot() -> bool {
    crate::toggled!("VICTORY_TEXTURE_START_HOT")
}

/// The `hot_until` of a texture at its first check under the guard, in
/// `frame`: [`HOT_FRAMES`] on from it if it starts hot, else `frame` itself,
/// not hot (`frame < hot_until` fails) but met, so that the switch turned on
/// while the title runs does not make every texture met before hot at once.
/// (Met in frame 0 it stays 0, and is met again at its next check.)
fn first_hot_until(frame: u64, start_hot: bool) -> u64 {
    if start_hot { frame + HOT_FRAMES } else { frame }
}

/// Every how many frames a partly mapped texture is read while the guards
/// see no write to it (reading around unmapped pages is slow).
const PARTIAL_EVERY: u64 = 30;

/// Whether a partly mapped texture last read in frame `at` is read again in
/// `frame`: once a frame while the guards see writes to it ([`partial_written`]),
/// else every [`PARTIAL_EVERY`]th frame. A texture streamed into pages mapped
/// with another's bytes was read with those, and kept them for up to 30
/// frames after its own texels landed: blocks of noise on the shirt of a
/// close-up.
fn partial_due(at: Option<u64>, frame: u64, written: bool) -> bool {
    at.is_none_or(|at| if written { frame != at } else { frame >= at + PARTIAL_EVERY })
}

/// Whether a write the guards see makes a partly mapped texture read again
/// the next frame (`VICTORY_PARTIAL_WRITTEN=0`: every 30th frame only, as
/// before; also by `VICTORY_AB`). From trustno1-coder/VIctory-NVIDIA
/// dbba4ad7 (101Leafy), on in another fork and measured free there;
/// part 3's P12.
fn partial_written() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_PARTIAL_WRITTEN").is_none_or(|v| v != "0"));
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PARTIAL_WRITTEN") {
        return on;
    }
    on
}

/// LOCAL (wt5 build38, bodnjenie14 12457b43 "Bink video flickering"): after
/// the hash finds a change the guard did not see, the texture stays hot this
/// many frames (`VICTORY_VIDEO_HOT_FRAMES`, 1,024 unless said; 64 before).
/// With 64 the intro video's ring slots went cold between their own changes
/// and showed frames from earlier again (wt5 r_fps2; the user confirmed
/// 1,024 fixed it). Only textures caught changing unseen get it, so the
/// world's static textures do not pay for it.
fn blind_hot_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_VIDEO_HOT_FRAMES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024)
    })
}

/// Whether a guarded texture whose memory the hash found changed although
/// the guard saw no write is hashed at every check for a while
/// ([`HOT_FRAMES`]), not every eighth frame. A title that writes such a
/// texture through another view of its pages (the guard sees none of it)
/// every frame, a video's frames in a ring of three, showed each one up
/// to eight frames late and in turns: the boot logo video and the loading
/// animation flickered between old and new pictures (fx-flicker run 1441:
/// the presented picture cycled through three, a new one every eight
/// frames). A texture also starts hot, for the ones written that way from
/// the start (the six-star screen of the first seconds, which the hash
/// never caught changing; [`start_hot`]). `VICTORY_TEXTURE_HOT=0`: every
/// eighth frame only, as before.
fn hot_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_HOT").is_none_or(|v| v != "0"))
}

// SAFETY: the staging mapping is written only at submission, under
// `last`'s lock; the title memory is only read.
unsafe impl Send for Staging {}
// SAFETY: as above.
unsafe impl Sync for Staging {}

static STAGING: Mutex<Option<HashMap<usize, Arc<Staging>>>> = Mutex::new(None);

/// The buffer a texture the host writes is copied through into the texture
/// of a view the title placed in its memory in another format
/// ([`alias`]): every level of every layer as each of the two formats lays
/// it out for a copy (the same bytes: the texels are as wide), the written
/// texture's layout first.
struct Through {
    buffer: ID3D12Resource,
    parts: Vec<(
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    )>,
}

/// The most levels times layers [`alias`] copies (a cube of nine levels).
const ALIAS_PARTS: u32 = 54;

// SAFETY: a device-local buffer only lists record copies with.
unsafe impl Send for Through {}
// SAFETY: as above.
unsafe impl Sync for Through {}

/// The copy buffers of [`alias`], by the placed view's texture.
static THROUGH: Mutex<Option<HashMap<usize, Arc<Through>>>> = Mutex::new(None);

/// Brings `placed`, the texture of a view the title placed in the memory
/// of `source` in another format (`crate::resource::alias_of`), up to date
/// with what the host wrote to `source`: the texels of every level and
/// layer are copied as they are, through a buffer (the host copies between
/// two formats of one texel width in no other way). Recorded the first time
/// the list reads the view
/// and again whenever the list used `source` in another way since (wrote
/// it, or read it itself). Leaves `placed` in the copy destination state,
/// as [`upload`] does. False if the copy cannot be made: the caller fills
/// the texture from title memory, as before.
pub(crate) fn alias(list: &HostList, placed: This, source: This) -> bool {
    const TARGET_OR_UNORDERED: u32 = 0x4 | 0x8;
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    // (All of its levels: the copy is level by level.)
    crate::resource::want_level(placed, 0);
    let (Some(to), Some(from)) = (
        crate::resource::host_resource(placed),
        crate::resource::host_resource(source),
    ) else {
        return false;
    };
    let Some(host) = host() else { return false };
    let through = {
        let mut map = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        match map.get(&(placed as usize)) {
            Some(through) => through.clone(),
            None => {
                // SAFETY: live textures.
                let (of_from, of_to) = unsafe { (from.GetDesc(), to.GetDesc()) };
                // Levels times layers (a volume's slices are one part).
                let count = |d: &D3D12_RESOURCE_DESC| {
                    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                        1
                    } else {
                        u32::from(d.DepthOrArraySize)
                    };
                    u32::from(d.MipLevels) * layers
                };
                let parts = count(&of_from);
                if parts == 0 || parts > ALIAS_PARTS || parts != count(&of_to) {
                    return false;
                }
                let mut rows = [(); 2]
                    .map(|()| vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts as usize]);
                let mut bytes = [0u64; 2];
                // SAFETY: plain queries; the out pointers are ours and
                // hold `parts` layouts each.
                unsafe {
                    host.device.GetCopyableFootprints(
                        &of_from,
                        0,
                        parts,
                        0,
                        Some(rows[0].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[0]),
                    );
                    host.device.GetCopyableFootprints(
                        &of_to,
                        0,
                        parts,
                        0,
                        Some(rows[1].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[1]),
                    );
                }
                let alike = rows[0].iter().zip(&rows[1]).all(|(a, b)| {
                    let (fa, fb) = (a.Footprint, b.Footprint);
                    a.Offset == b.Offset
                        && (fa.Width, fa.Height, fa.Depth, fa.RowPitch)
                            == (fb.Width, fb.Height, fb.Depth, fb.RowPitch)
                });
                if bytes[0] == 0 || bytes[0] != bytes[1] || !alike {
                    return false;
                }
                let Some(buffer) = host.uav_buffer(bytes[0]) else {
                    return false;
                };
                crate::host::name(&buffer, || {
                    format!(
                        "alias copy {}x{} f{} to f{}",
                        of_from.Width, of_from.Height, of_from.Format.0, of_to.Format.0
                    )
                });
                tracing::info!(
                    view = ?placed,
                    texture = ?source,
                    width = of_from.Width,
                    height = of_from.Height,
                    parts,
                    written_as = of_from.Format.0,
                    read_as = of_to.Format.0,
                    "a view placed in the memory of a texture the host writes, in another format: read from that texture by a copy on the host"
                );
                let [of_written, of_read] = rows;
                let through = Arc::new(Through {
                    buffer,
                    parts: of_written.into_iter().zip(of_read).collect(),
                });
                map.insert(placed as usize, through.clone());
                through
            }
        }
    };
    let first = list.first_use(placed as usize);
    // The source's first use in the list records nothing (its prelude
    // brings it to the state); a use in another way since the last copy
    // shows as a change of state.
    let before = list.transition(source, COPY_SOURCE).map(|(texture, before)| {
        let state = crate::host::legal_state(texture, COPY_SOURCE);
        let barrier = crate::host::transition(
            texture,
            D3D12_RESOURCE_STATES(before as i32),
            D3D12_RESOURCE_STATES(state as i32),
        );
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
        before
    });
    if !first && before.is_none() {
        return true;
    }
    card_writes(list, placed, to, None);
    crate::list::ensure_state_as(list, placed, COPY_DEST, crate::list::Use::Upload);
    let part = |texture: &ID3D12Resource, index: usize| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index as u32,
        },
    };
    let rows = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(&through.buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, read, written) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("alias copy of {source:?} into {placed:?}"));
    // SAFETY: an open list and live resources; the buffer is as big as
    // the footprints and rests in the common state between copies.
    unsafe {
        list.list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, common, written)]);
        for (index, (of_written, _)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&rows(of_written), 0, 0, 0, &part(from, index), None);
        }
        list.list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, written, read)]);
        for (index, (_, of_read)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&part(to, index), 0, 0, 0, &rows(of_read), None);
        }
        list.list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, read, common)]);
    }
    list.keep(&through.buffer);
    // A draw that also writes the source (a view of it handled before
    // this one) needs it in that state again; the next read of the alias
    // then copies once more, as it must after a write.
    if let Some(before) = before
        && before & TARGET_OR_UNORDERED != 0
    {
        crate::list::ensure_state_as(list, source, before, crate::list::Use::Upload);
    }
    true
}

/// Whether a texture refresh that finds the runtime remapping title memory
/// goes on without waiting for it (`VICTORY_TEXTURE_NO_WAIT=1`; off by
/// default).
///
/// A texture whose memory is all mapped is read in place, under a lock
/// the runtime takes alone while it changes a mapping
/// (`crate::watch::title_memory_reading`), so that no page goes away under
/// the read. While the world streams in the runtime remaps all the time,
/// and each of the frame's 150-360 refreshes waited for it: runs 99-101
/// have 4, 15 and 16 frame lines with over 300 ms of "textures", up to
/// 3,708 ms, and on every one of them the wait for this lock is the whole
/// of it (1,345 of 1,381 ms; 3,630 of 3,708; the write-watch askings 3-12
/// ms, the texture's own lock 0).
///
/// With the switch the refresh asks for the lock without waiting. If the
/// runtime has it, the texture is read through the kernel instead, which
/// needs no lock: it fails if a page is not there, and then the texture is
/// left as it is and read at its next refresh, a frame later. A read
/// through the kernel costs about 0.6 ms a megabyte against 0.3 in place.
///
/// What changes for the picture: a texture that arrives while the runtime
/// is remapping may show a frame later. A staging buffer that holds nothing
/// yet is filled with what is there all the same ([`fill_unlocked`]): a list
/// has recorded the upload from it by then.
fn no_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_NO_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a refresh that does not wait ([`no_wait`]) and finds a page
/// missing fills a staging buffer that was never filled from the pages that
/// are there (`VICTORY_TEXTURE_FILL=0`: it was left as it was made).
///
/// Left for the next refresh, it was uploaded as it was: the upload is
/// recorded before the refresh, and a texture picked by index has no next
/// refresh (its staging buffer goes with the upload). A texture the title
/// holds only the smaller levels of is never all there, so whenever the
/// runtime was remapping at that moment, its levels became zeros on the
/// card, good ones too: of 16,135 textures a recorded frame's slots show,
/// 2,382 had zeros in the first level shown; 137 of that frame's 787 repeated
/// uploads put zeros over a filled level (run pic1-1; 68,700 refreshes left
/// in the 150 s of world of run play1).
fn fill_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_FILL").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line, with [`no_wait`]: refreshes that read
/// through the kernel because title memory was being remapped, and those
/// left for the next refresh because a page was not there; staging buffers
/// filled from the pages there ([`fill_unlocked`]), and of them those that
/// got less than was mapped (their slots are looked at again).
pub(crate) static UNLOCKED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Whether a texture refresh that would wait for the runtime to finish
/// remapping title memory ([`no_wait`] off, as the NVIDIA launcher has it)
/// first reads the texture whole through the kernel, and waits only if a
/// page of it is not there (`VICTORY_EXACT_NO_WAIT=1`; off by default; also
/// by `VICTORY_AB`).
///
/// A read through the kernel that succeeds got every byte as title memory
/// holds it at that moment, which is what waiting gave; it fails, rather than
/// reading something else, where a page is away, and then the refresh waits
/// as before. So unlike [`no_wait`] no texture is left as it was or filled
/// with zeros (the rainbow, pixelated skin `VICTORY_TEXTURE_NO_WAIT=0` is
/// kept for). Committed, the read then goes the way a read in place under
/// the lock goes ([`Staging::judge`]); a texture not all there is waited
/// for and read as before. The write-watched textures read in place
/// ([`in_place_read`]) are read through the copy instead while the runtime
/// remaps, as they are with that switch off; the look threads' turn hashes
/// ([`behind`]) read through the kernel the same way. A read through the
/// kernel costs about 0.6 ms a megabyte against 0.3 in place.
///
/// trustno1-coder/VIctory-NVIDIA 3cb7b8f1 (`VICTORY_EXACT_NO_WAIT`, there for
/// the refreshes before a bake, which waited even with
/// `VICTORY_TEXTURE_NO_WAIT=1`; GPL-3.0): the texture refreshes of a
/// cutscene second were 866 ms a frame, 808 of them waiting for title memory
/// to hold still (their diagnostics run of 2026-11-26). To check in the
/// title: captures of the opening cutscene and of the faces with it cycled,
/// `VICTORY_REFRESH_CHECK=1`.
fn exact_no_wait() -> bool {
    crate::asked!("VICTORY_EXACT_NO_WAIT")
}

/// Whether a texture refresh that copies the texture's memory under the
/// lock that keeps title memory mapped (`crate::watch::title_memory_reading`)
/// lets go of it as soon as the copy is made, not after hashing and
/// detiling the copy (`VICTORY_SHORT_REMAP_LOCK=1`; off by default; also by
/// `VICTORY_AB`). The runtime waits for that lock to remap title memory, and
/// the refreshes queued behind a waiting remap wait too. The bytes hashed and
/// detiled are the same copy either way.
///
/// The copies: a partly mapped texture, one read through the copy
/// (`VICTORY_TEXTURE_COPY=1`) or with views in the runtime's books alone.
/// Not a texture with levels on demand: its detiling asks which levels are
/// mapped, which has to agree with the bytes it was given. A texture read in
/// place (the usual way, and the write-watched ones with
/// `VICTORY_TEXTURE_IN_PLACE_READ=1`) makes no copy, so the lock is held to
/// the end of its detiling as before: an extra copy to let go sooner would
/// cost the submitting thread about 0.6 ms a megabyte, the time in-place
/// reads save. A refresh that reads through the kernel without the lock
/// ([`exact_no_wait`], [`no_wait`]) holds nothing to let go of.
///
/// stellarr-studio/kelvaroq patch 0004 (`SHORT_REMAP_LOCK`; GPL-3.0-or-later):
/// a synthetic 2048x1024 texture hashed and detiled while a remap waited,
/// 4,803 us of waiting before, 1,069 after (the number given for their
/// patches 0004 and 0037). Tried in the title by a tester with no gain; to
/// measure.
fn short_remap_lock() -> bool {
    crate::asked!("VICTORY_SHORT_REMAP_LOCK")
}

/// Since the last frame line: refreshes that let go of the lock after the
/// copy ([`short_remap_lock`]).
static SHORT_RELEASED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn short_counted() {
    SHORT_RELEASED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// For the frame line (`crate::host::split_line`), when any: per frame,
/// refreshes that let go of the remap lock after the copy
/// ([`short_remap_lock`]), texture reads by range and of them those beside
/// a change of mapping (`crate::watch::scoped_remap`), staging buffers of a
/// class taken from the kept ones, made, and let go of past the budget, and
/// the bytes kept (`crate::pool` `classes`).
#[cfg(feature = "diagnostics")]
pub(crate) fn remap_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let short = SHORT_RELEASED.swap(0, Relaxed);
    let scoped: [u64; 2] = std::array::from_fn(|i| crate::watch::SCOPED_READS[i].swap(0, Relaxed));
    let classes: [u64; 3] = std::array::from_fn(|i| crate::pool::CLASS_STATS[i].swap(0, Relaxed));
    if short == 0 && scoped == [0; 2] && classes == [0; 3] {
        return;
    }
    let f = |n: u64| n as f64 / frames.max(1e-9);
    tracing::info!(
        "texture remap and staging, per frame: {:.1} let go of the remap lock after the copy (VICTORY_SHORT_REMAP_LOCK is {}), \
         {:.1} texture refreshes by range, {:.1} of them beside a change of mapping (VICTORY_TEXTURE_SCOPED_REMAP is {}), \
         staging buffers of a class {:.1} taken again, {:.1} made, {:.1} let go of, {:.1} MB kept",
        f(short),
        if short_remap_lock() { "on" } else { "off" },
        f(scoped[0]),
        f(scoped[1]),
        if crate::watch::scoped_remap() { "on" } else { "off" },
        f(classes[0]),
        f(classes[1]),
        f(classes[2]),
        crate::pool::class_bytes() as f64 / 1e6,
    );
}

/// Since the last frame line, with [`exact_no_wait`] and the runtime
/// remapping title memory: refreshes read through the kernel without
/// waiting, reads that found a page away (and waited), write-watched
/// textures read through the copy instead of in place, turn hashes of the
/// look threads read through the kernel.
static EXACT_UNLOCKED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn exact_counted(slot: usize) {
    EXACT_UNLOCKED[slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// For the frame line (`crate::host::split_line`): [`EXACT_UNLOCKED`] per
/// frame, when any.
#[cfg(feature = "diagnostics")]
pub(crate) fn exact_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let n: [u64; 4] = std::array::from_fn(|i| EXACT_UNLOCKED[i].swap(0, Relaxed));
    if n.iter().all(|&n| n == 0) {
        return;
    }
    let f = |i: usize| n[i] as f64 / frames.max(1e-9);
    tracing::info!(
        "texture refreshes while title memory was remapped, per frame (VICTORY_EXACT_NO_WAIT is {}): {:.1} read through the \
         kernel without waiting, {:.1} found a page away and waited, {:.1} write-watched read through the copy, {:.1} turn \
         hashes read through the kernel",
        if exact_no_wait() { "on" } else { "off" },
        f(0),
        f(1),
        f(2),
        f(3),
    );
}

/// Since the last frame-rate line, of texture refreshes on every thread, in
/// microseconds: waiting for the texture's own lock (another thread is
/// refreshing the same texture), asking the write watch and the guards,
/// waiting for title memory to hold still (the lock the runtime takes
/// alone while it remaps, `crate::watch::title_memory_reading`), and the
/// refreshes in all.
///
/// While the world streams in, the frame line's "textures" is seconds a
/// frame in some runs and tenths in others for the same megabytes (2,566
/// ms for 110 MB in run 93, 314 ms for 132 MB in run 91; before these
/// counters, runs 81, 83, 85 and 94 each had lines of 1.5-2.9 s), and the
/// submitting thread is not running while it lasts (run 93: 240-310 ms of
/// its own time a frame beside 1,100-1,800 ms of "textures"): it waits.
/// These say for what.
pub(crate) static REFRESH_WAITS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Bytes of textures hashed, by why (since the last frame line): partly
/// mapped, written by the guard's account, its turn (every eighth frame),
/// hot (a change the guard did not see, lately), and the others (memory
/// with no guard, a first look). What a hash of only the written parts
/// would save is the "written" share (list review T-0, T-1).
pub(crate) static HASHED_WHY: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Whether a texture's refresh asks the write watch into the thread's buffer
/// (`crate::watch::with_writes`) and keeps no list of the pages written but
/// where it needs one: whether any was written since its last look is all
/// the guarded texture's look and an unchanged write-watched texture need
/// (`VICTORY_TEXTURE_ASK_SCRATCH=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs; read once a refresh). Each refresh
/// made a list of the pages written since tracking began over the texture's
/// memory (`crate::watch::writes`), thousands a frame, mostly to find none
/// newer than its last look. The same answers either way.
///
/// After trustno1-coder/VIctory-NVIDIA 06ff01a6 (ghptc, 29 Nov, GPL-3.0;
/// "Skip collecting write journal pages for texture refreshes",
/// `writes_since`; unmeasured there; part 3's #23). Here the thread's
/// buffer of `VICTORY_REFRESH_SCRATCH` (on) holds the pages instead of a
/// journal walk of its own, and a write-watched texture that was written
/// gets its list as before.
fn ask_scratch() -> bool {
    crate::asked!("VICTORY_TEXTURE_ASK_SCRATCH")
}

/// `f`'s result, its time added to [`REFRESH_WAITS`]' place `slot`.
fn waited<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    REFRESH_WAITS[slot].fetch_add(started.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    out
}

thread_local! {
    /// Room to read a texture's memory into: one buffer per submitting
    /// thread. Each texture kept its own, a second copy in memory of every
    /// write-watched or partly mapped texture ever sampled, for the run.
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The most a thread's read buffer ([`READ`]) keeps between textures. It
/// kept the largest texture the thread ever read, for the run, on every
/// thread that reads them; a larger read now gets a buffer of its own that
/// goes with it. (Its length and its capacity: a `Vec` grows by doubling.)
const READ_KEPT: usize = 32 << 20;

/// Calls `f` with `size` bytes of this thread's read buffer (their
/// contents are whatever the last texture left).
fn with_read<R>(size: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
    if size > READ_KEPT {
        return f(&mut vec![0; size]);
    }
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < size {
            // Past half the limit, grown by what is needed only: doubled,
            // it would keep more than the limit.
            if read.capacity() < size && read.capacity() > READ_KEPT / 2 {
                let more = size - read.len();
                read.reserve_exact(more);
            }
            read.resize(size, 0);
        }
        f(&mut read[..size])
    })
}

#[cfg(test)]
mod read_tests {
    use super::{READ, READ_KEPT, with_read};

    /// What a thread keeps between reads stays within the limit, a larger
    /// read is of its own, and the bytes asked are there each time.
    #[test]
    fn a_thread_keeps_no_more_than_the_limit() {
        std::thread::spawn(|| {
            with_read(READ_KEPT + 1, |bytes| {
                assert_eq!(bytes.len(), READ_KEPT + 1);
                bytes.fill(1);
            });
            assert_eq!(READ.with(|read| read.borrow().capacity()), 0);
            with_read(1 << 20, |bytes| bytes.fill(2));
            with_read(24 << 20, |bytes| bytes[0] = 3);
            with_read(29 << 20, |bytes| assert_eq!((bytes.len(), bytes[0]), (29 << 20, 3)));
            assert!(READ.with(|read| read.borrow().capacity()) <= READ_KEPT);
            with_read(READ_KEPT, |bytes| assert_eq!(bytes.len(), READ_KEPT));
            assert!(READ.with(|read| read.borrow().capacity()) <= READ_KEPT);
        })
        .join()
        .unwrap();
    }
}

/// Whether a texture all of whose memory is mapped is read through the
/// kernel's copy instead of in place (`VICTORY_TEXTURE_COPY=1`; off by
/// default). Round 3 of the memory work read every such texture that way
/// to be safe from pages taken away under the read; it cost 0.6 ms per MB
/// against 0.3 in place (90-105 ms a frame while the world streams in, runs
/// 72 and 73, against 20-40), and both runs with it lost the graphics
/// device, for a reason not found. The read in place is safe now for
/// another reason (`crate::watch::title_memory_reading`); this switch is
/// left to tell whether the copy was what lost the device.
fn through_copy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_COPY").is_some_and(|v| v == "1"))
}

/// Calls `f` with the `size` bytes of title memory at `memory`, read
/// through the kernel into this thread's read buffer; pages that are not
/// there read as zeros. The bytes are those a read in place would see.
fn with_title<R>(memory: *const u8, size: usize, f: impl FnOnce(&[u8]) -> R) -> R {
    with_read(size, |read| {
        crate::host::copy_mapped(read.as_mut_ptr(), memory, size, false);
        f(read)
    })
}

/// Staging buffers alive (also those only a list still holds) and their
/// bytes.
static STAGED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];


/// For the memory line: staging buffers alive, their bytes, and how many
/// of them their texture still has (the others wait for a list's reset).
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 3] {
    use std::sync::atomic::Ordering::Relaxed;
    let kept = STAGING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, |map| map.len() as u64);
    [STAGED[0].load(Relaxed), STAGED[1].load(Relaxed), kept]
}

/// Staging buffers let go as idle since the start, and their bytes.
static LET_GO: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// For the memory line: staging buffers let go as idle, and their bytes.
#[cfg(feature = "diagnostics")]
pub(crate) fn let_go() -> [u64; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    [LET_GO[0].load(Relaxed), LET_GO[1].load(Relaxed)]
}

/// Lets go of the staging buffers no list recorded a use of for `IDLE_MS`
/// and `IDLE_FRAMES` frames and no list holds: a staging buffer is system memory the size of its
/// texture, kept so that an unchanged texture is not uploaded again, and
/// those of textures no longer sampled were kept for the run (2,246 of
/// them, 2.1 GB, at the end of run 24). The next list that samples such a
/// texture makes a staging buffer anew, detiles and uploads once more.
/// Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    use std::sync::atomic::Ordering::Relaxed;
    const IDLE_FRAMES: u64 = 4;
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = map.as_mut() else {
        return;
    };
    if map.is_empty() {
        return;
    }
    let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
    // A list that recorded an upload or a check holds the staging until it
    // is reset: one only the table holds is named by no list, recorded or
    // running.
    let (mut went, mut bytes) = (0u64, 0u64);
    let (mut emptied, mut emptied_bytes) = (0u64, 0u64);
    let quiet_ms = room_quiet_ms();
    map.retain(|_, s| {
        let held = Arc::strong_count(s) > 1;
        let keep = held || !crate::host::long_ago(s.used.load(Relaxed), idle_ms, IDLE_FRAMES);
        if !keep {
            let had = s.room_bytes();
            LET_GO[0].fetch_add(1, Relaxed);
            LET_GO[1].fetch_add(had, Relaxed);
            went += 1;
            bytes += had;
        } else if !held && quiet_ms > 0 && s.room_idle(quiet_ms) {
            // Sampled still, unchanged: the host texture holds its bytes.
            emptied_bytes += s.room_bytes();
            emptied += 1;
            s.let_room_go();
        }
        keep
    });
    if went > 0 {
        crate::host::trail(|| format!("sweep: {went} staging buffers of textures let go ({} KiB), held by no list", bytes >> 10));
    }
    if emptied > 0 {
        ROOM_LET_GO[0].fetch_add(emptied, Relaxed);
        ROOM_LET_GO[1].fetch_add(emptied_bytes, Relaxed);
        crate::host::trail(|| {
            format!("sweep: {emptied} staging buffers of unchanged textures emptied ({} KiB)", emptied_bytes >> 10)
        });
    }
}

/// Staging memory let go of textures still sampled ([`Staging::let_room_go`])
/// since the start, and its bytes.
pub(crate) static ROOM_LET_GO: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// How long a texture's contents must have stayed as detiled before its
/// staging memory goes while the texture is still sampled, in ms
/// (`VICTORY_STAGING_QUIET_S`, 10; 0: kept while sampled, as before).
///
/// A staging buffer is the PC's memory the size of its texture, and the
/// only reader of its bytes is the upload copies recorded from it: once the
/// host texture holds them, they are a third copy of the texture (beside
/// title memory and the card's). It was kept for as long as lists sampled
/// the texture, so that a change could be detiled into it: every texture of
/// the view, for the run. A change detiles the whole texture anyway; the
/// memory is taken again for it, from the pool's blocks.
fn room_quiet_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_STAGING_QUIET_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(10) * 1000
    })
}

/// Textures the host GPU wrote by a copy or resolve: their contents are on
/// the host, not in title memory, which stays as it was.
static HOST_WRITTEN: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

/// A host copy or resolve writes `resource`.
pub(crate) fn host_written(resource: This) {
    let new = {
        let mut set = HOST_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        set.get_or_insert_with(Default::default).insert(resource as usize)
    };
    // Diagnostics (run 177): where its title memory is, for placed views
    // the title reads that memory through ([`placed_in_host_written`]).
    if new && let Some((at, desc)) = crate::resource::texture_memory(resource) {
        // SAFETY: 56 bytes in the description's layout.
        let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
        let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
        if !at.is_null() && bytes > 0 {
            HOST_WRITTEN_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(at as u64, (bytes, words[4], words[6], words[7], words[8], resource as usize));
        }
    }
}

/// Textures a host copy or resolve writes, as the lists that write them are
/// submitted ([`host_write_listed`]), for [`guard_upload`].
static WRITE_SUBMITTED: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

/// A host copy or resolve recorded in `list` writes `resource`: noted when
/// `list` is submitted, in the order of its steps ([`guard_upload`]).
pub(crate) fn host_write_listed(list: &HostList, resource: This) {
    if !upload_guard() {
        return;
    }
    let resource = resource as usize;
    list.defer_host(move || {
        WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(resource);
    });
}

/// Whether an upload of a texture from title memory is skipped on the card
/// when a list submitted before it wrote the texture on the host
/// (`VICTORY_UPLOAD_GUARD`, on unless `0`).
///
/// The check at recording ([`host_written`]) sees only host writes recorded
/// before: a list recorded on another thread at the same time, or earlier
/// but submitted first, copied into the texture, and this list's upload of
/// title memory then put the title's old bytes over the copy. A face in
/// noise or black for a whole scene, about one launch in three. Now the
/// upload is predicated on a word this list's submission sets, after the
/// submissions ahead of it have said what they wrote. From
/// trustno1-coder/VIctory-NVIDIA e530c003 (aventureroestelar-source, after
/// ZigZagBoi1; GPL-3.0), part 3's P4.
fn upload_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UPLOAD_GUARD").is_none_or(|v| v != "0"))
}

/// The words [`guard_upload`] predicates on: an upload buffer of
/// [`GUARD_SLOTS`] eight-byte words, given out in turn.
const GUARD_SLOTS: u64 = 1 << 18;
static GUARD_WORDS: std::sync::OnceLock<Option<(ID3D12Resource, usize)>> = std::sync::OnceLock::new();
static GUARD_NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Predicates what `list` records next on a word set at its submission:
/// nonzero (the copies skipped) if a list submitted before it wrote
/// `resource` on the host ([`WRITE_SUBMITTED`]). Whether it did; the caller
/// ends the predication after the upload's copies ([`unguard_upload`]).
fn guard_upload(list: &HostList, resource: This) -> bool {
    if !upload_guard() {
        return false;
    }
    // SAFETY: an open list's type.
    let kind = unsafe { list.list.GetType() };
    if kind != D3D12_COMMAND_LIST_TYPE_DIRECT && kind != D3D12_COMMAND_LIST_TYPE_COMPUTE {
        return false;
    }
    let Some((buffer, words)) = GUARD_WORDS
        .get_or_init(|| {
            let host = crate::host::host()?;
            let (buffer, data) = host.upload_buffer(GUARD_SLOTS * 8)?;
            crate::host::name(&buffer, || "texture uploads' guards".to_owned());
            Some((buffer, data as usize))
        })
        .as_ref()
    else {
        return false;
    };
    let slot = GUARD_NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % GUARD_SLOTS;
    let at = (*words + slot as usize * 8) as *mut u64;
    // SAFETY: a word of the buffer's own mapping, which lives for the run.
    unsafe { at.write_volatile(0) };
    let resource = resource as usize;
    let at = at as usize;
    list.defer_host(move || {
        let wrote = WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|set| set.contains(&resource));
        // SAFETY: as above; the list that reads it is not on the card yet.
        unsafe { (at as *mut u64).write_volatile(u64::from(wrote)) };
    });
    // SAFETY: an open direct or compute list; the buffer lives for the run,
    // in an upload heap (readable for predication).
    unsafe { list.list.SetPredication(buffer, slot * 8, D3D12_PREDICATION_OP_NOT_EQUAL_ZERO) };
    true
}

/// Ends [`guard_upload`]'s predication.
fn unguard_upload(list: &HostList) {
    // SAFETY: an open list.
    unsafe { list.list.SetPredication(None, 0, D3D12_PREDICATION_OP_EQUAL_ZERO) };
}

/// The title memory of textures the host copied into, by address: bytes
/// and description words 4, 6, 7 and 8 (width, height, layers and levels,
/// format).
static HOST_WRITTEN_AT: Mutex<std::collections::BTreeMap<u64, (u64, u32, u32, u32, u32, usize)>> =
    Mutex::new(std::collections::BTreeMap::new());

/// A texture the title placed at `address` (description words `desc`) was
/// made: says so once if it lies in the memory of a texture the host
/// copied into ([`host_written`]). Its own host copy is filled from title
/// memory, which the copy never reached: the copied texels are on the
/// card in the other texture, where no shader that reads this view finds
/// them.
pub(crate) fn placed_in_host_written(address: u64, desc: &[u32; 14]) {
    let hit = {
        let map = HOST_WRITTEN_AT.lock().unwrap_or_else(|e| e.into_inner());
        map.range(..=address)
            .next_back()
            .filter(|(at, d)| address < **at + d.0)
            .map(|(at, d)| (*at, *d))
    };
    if let Some((at, (bytes, width, height, layers_levels, format, _))) = hit {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
            tracing::warn!(
                view_address = format_args!("{address:#x}"),
                view_offset = address - at,
                view_width = desc[4],
                view_height = desc[6],
                view_layers_levels = format_args!("{:#x}", desc[7]),
                view_format = desc[8],
                copied_address = format_args!("{at:#x}"),
                copied_bytes = bytes,
                copied_width = width,
                copied_height = height,
                copied_layers_levels = format_args!("{layers_levels:#x}"),
                copied_format = format,
                "HERO LEAD: a placed texture view lies in the memory of a texture the host copied into: it is filled from title memory, which the copy never reached"
            );
        }
    }
}

/// Whether the host GPU wrote `resource` by a copy or resolve
/// ([`host_written`]): its host copy cannot be made again from title
/// memory.
pub(crate) fn host_wrote(resource: usize) -> bool {
    HOST_WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&resource))
}

/// The title released a resource.
pub(crate) fn forget(resource: usize) {
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = map.as_mut() {
        map.remove(&resource);
    }
    live::remove(resource);
    let mut set = HOST_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(set) = set.as_mut() {
        set.remove(&resource);
    }
    drop(set);
    if let Some(set) = WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        set.remove(&resource);
    }
    // Its memory may be given to other textures now (run 177: most of the
    // "HERO LEAD" lines were views in memory a released texture had held).
    HOST_WRITTEN_AT.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, d| d.5 != resource);
    let mut through = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(through) = through.as_mut() {
        through.remove(&resource);
    }
}

/// Whether `resource`'s host copy takes its contents from title memory:
/// a texture the host GPU does not render to or write.
pub(crate) fn title_written(texture: &ID3D12Resource) -> bool {
    const TARGET_DEPTH_UNORDERED: i32 = 0x7;
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Flags.0 & TARGET_DEPTH_UNORDERED == 0
}

/// Records, once per list, the copy of `resource`'s staging buffer into
/// its host copy, and the detiling that refreshes the staging buffer at
/// submission if the memory changed. Leaves the texture in the copy
/// destination state.
pub(crate) fn upload(list: &HostList, resource: This, _texture: &ID3D12Resource) {
    upload_from(list, resource, 0);
}

thread_local! {
    /// The thread records uploads for a draw that bakes from them.
    pub(crate) static BAKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The thread records the upload of a texture picked by index, of which
    /// that many bytes were found mapped just now (`u64::MAX`: not asked).
    pub(crate) static PICKING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Whether a staging buffer made for one upload of a texture picked by index
/// is filled without asking the write watch and the guards
/// (`VICTORY_TEXTURE_ONCE=0`: with, as before). What they say is for the next
/// refresh, and there is none: the buffer goes with the upload. Asking guards
/// the texture's blocks (a change of protection, under the lock every other
/// refresh wants), and the title's next write there faults to open them.
fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_ONCE").is_none_or(|v| v != "0"))
}

/// A 128-bit digest of `bytes`, to tell a texture's memory changed. (Not a
/// cryptographic one, which took 0.27 ms a megabyte, four times the detiling
/// it was to spare; nobody makes up textures to collide.) The XXH3-style one
/// with [`wide_digest`], the one of AES rounds with [`aes_digest`], else
/// [`digest_folded`]. The digests are only compared with one another inside
/// one run, none is written out, and which one is used cannot change during
/// it: they need not agree on a value.
pub(crate) fn digest(bytes: &[u8]) -> Digest {
    if wide_digest() {
        return Digest(quick::digest_wide(bytes));
    }
    #[cfg(target_arch = "x86_64")]
    if aes_digest() {
        // SAFETY: `aes_digest` found AES-NI, and every x86-64 processor has
        // SSE2.
        return unsafe { digest_aes(bytes) };
    }
    digest_folded(bytes)
}

/// [`digest`] of eight 128-bit lanes of AES rounds over 128 bytes at a time:
/// lane `i` takes the block's `i`-th 16 bytes with `aesenc` (a round of AES
/// with those bytes as its round key). They are eight independent chains,
/// which hide the latency of the rounds. Before the lanes meet, each goes
/// through two more rounds on its own, so that a change in one of the last
/// blocks has spread over all 16 bytes of its lane: with the lanes met by
/// one round, as in `aesenc(lane0, lane1)`, two single-bit changes in two
/// lanes cancelled one time in about 2^7 (the negative control of
/// `no_two_changes_cancel_in_the_aes_digest`). The length is mixed in at
/// the end. From another fork ([`aes_digest`]).
///
/// # Safety
/// The processor has AES-NI and SSE2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "aes,sse2")]
unsafe fn digest_aes(bytes: &[u8]) -> Digest {
    use std::arch::x86_64::{__m128i, _mm_aesenc_si128, _mm_loadu_si128, _mm_set_epi64x, _mm_storeu_si128, _mm_xor_si128};
    // SAFETY: the intrinsics need the features this function enables, and the
    // loads and the store are of 16 bytes inside the block, the padded block
    // and `out`.
    unsafe {
        // Round keys, a different one for every `i`: two multiplications of
        // the splitmix constants by `i + 1`, folded.
        let key = |i: u64| {
            let x = (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let lo = (x ^ x >> 29).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let hi = (x ^ x >> 31).wrapping_mul(0x94d0_49bb_1331_11eb);
            _mm_set_epi64x((hi ^ hi >> 32) as i64, (lo ^ lo >> 32) as i64)
        };
        let mut lane: [__m128i; 8] = std::array::from_fn(|i| key(i as u64));
        let mut absorb = |block: &[u8; 128]| {
            let at = block.as_ptr().cast::<__m128i>();
            for (i, one) in lane.iter_mut().enumerate() {
                *one = _mm_aesenc_si128(*one, _mm_loadu_si128(at.add(i)));
            }
        };
        let mut blocks = bytes.chunks_exact(128);
        for block in &mut blocks {
            absorb(block.try_into().unwrap_or(&[0; 128]));
        }
        let rest = blocks.remainder();
        let mut last = [0u8; 128];
        last[..rest.len()].copy_from_slice(rest);
        absorb(&last);
        let mut met = _mm_set_epi64x(bytes.len() as i64, !(bytes.len() as i64));
        for (i, one) in lane.iter().enumerate() {
            let own = _mm_aesenc_si128(_mm_aesenc_si128(*one, key(8 + i as u64)), key(16 + i as u64));
            met = _mm_xor_si128(met, own);
        }
        let met = _mm_aesenc_si128(_mm_aesenc_si128(met, key(24)), key(25));
        let mut out = [0u8; 16];
        _mm_storeu_si128(out.as_mut_ptr().cast(), met);
        Digest(u128::from_le_bytes(out))
    }
}

/// [`digest`] of four lanes of folded multiplications over 64 bytes at a
/// time (the only one before `VICTORY_DIGEST_AES`): 23.5 GB/s at every size
/// on a Ryzen 7 7800X3D, the multiplications being the limit and not the
/// memory.
fn digest_folded(bytes: &[u8]) -> Digest {
    const K: [u64; 8] = [
        0xa076_1d64_78bd_642f,
        0xe703_7ed1_a0b4_28db,
        0x8ebc_6af0_9c88_c6e3,
        0x5899_65cc_7537_4cc3,
        0x1d8e_4e27_c47d_124f,
        0xeb44_acca_b455_d165,
        0x9e37_79b9_7f4a_7c15,
        0xc2b2_ae3d_27d4_eb4f,
    ];
    let fold = |a: u64, b: u64| {
        let p = u128::from(a) * u128::from(b);
        p as u64 ^ (p >> 64) as u64
    };
    let word = |b: &[u8]| {
        let mut w = [0; 8];
        w[..b.len()].copy_from_slice(b);
        u64::from_le_bytes(w)
    };
    let mut lanes = [K[0], K[1], K[2], K[3]];
    let mut step = |block: &[u8; 64]| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let a = word(&block[16 * i..16 * i + 8]);
            let b = word(&block[16 * i + 8..16 * i + 16]);
            // (What went in is added again: a product with a factor of zero
            // forgets neither the lane nor the block.)
            *lane = fold(a ^ K[4 + i], b ^ *lane).wrapping_add(a.rotate_left(23) ^ lane.rotate_left(41)) ^ b;
        }
    };
    let mut blocks = bytes.chunks_exact(64);
    for block in &mut blocks {
        step(block.try_into().unwrap_or(&[0; 64]));
    }
    let rest = blocks.remainder();
    let mut last = [0u8; 64];
    last[..rest.len()].copy_from_slice(rest);
    step(&last);
    let len = bytes.len() as u64;
    let low = fold(lanes[0] ^ K[1], lanes[1] ^ len) ^ fold(lanes[2] ^ K[3], lanes[3] ^ K[5]);
    let high = fold(lanes[0].rotate_left(32) ^ K[6], lanes[2] ^ len) ^ fold(lanes[1].rotate_left(32) ^ K[7], lanes[3] ^ K[2]);
    Digest(u128::from(low) << 64 | u128::from(high))
}

/// See [`digest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Digest(u128);

/// [`upload`] of the levels from `first` on, the ones a view shows: of a
/// texture the title placed there may be no memory of the larger ones, and
/// what lies there is another texture's. (After victory-amd 4436f8f1.)
pub(crate) fn upload_from(list: &HostList, resource: This, first: u32) {
    let first = if crate::resource::held_only() { first } else { 0 };
    // Already seen by this list at this level: every way below returns at
    // once then, so the global set's lock is not needed (list review RC-1).
    if list.used(1 << 63 | (resource as usize) << 4 | first as usize & 15) {
        return;
    }
    let host_written = HOST_WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&(resource as usize)));
    // shortcut: a texture the host copied into keeps the host's contents
    // even if the title later writes its memory too.
    if host_written {
        return;
    }
    // Once a list for each first level; not again for one that the list's
    // upload of larger ones held too.
    if !list.first_use(1 << 63 | (resource as usize) << 4 | first as usize & 15) {
        return;
    }
    if !list.first_use(resource as usize) && staged_from(resource) <= first {
        return;
    }
    let Some(copy) = crate::resource::host_copy(resource) else {
        return;
    };
    let texture = &copy.texture;
    ahead::listed(&copy);
    let Some(staging) = staging(resource, &copy, first) else {
        return;
    };
    use std::sync::atomic::Ordering::Relaxed;
    let picking = PICKING.get();
    if picking.is_none() {
        // A draw samples it through a table: kept and checked from here on.
        staging.once.store(false, Relaxed);
    }
    staging.used.store(crate::host::moment(), Relaxed);
    // Levels on demand: a view of the texture now starts at another
    // level, or another texture now starts inside its span, with no byte
    // of its memory changed. The levels are judged anew: detiled again at
    // this list's submission, and uploaded by this list.
    if staging.on_demand && staging.judgement() != staging.judged() {
        staging.forget();
        staging.dirty.store(true, Relaxed);
    }
    // Levels on demand: the last upload left a held level without tiles
    // (the card had no room, or no heap could be had), and nothing else
    // would record an upload again until the title writes the texture: the
    // level stayed empty, the texture blurred or black. Asked again about
    // once a second, and only when the card has room; the staging buffer
    // still holds the level's bytes.
    if staging.on_demand {
        let since = staging.waiting.load(Relaxed);
        if since != 0 && crate::host::long_ago(since, 1000, 2) {
            if crate::resource::room_lately() {
                staging.waiting.store(0, Relaxed);
                staging.dirty.store(true, Relaxed);
                crate::tiles::STATS[10].fetch_add(1, Relaxed);
            } else {
                staging.waiting.store(crate::host::moment().max(1), Relaxed);
            }
        }
    }
    // The host texture has the staging buffer's contents: only the check
    // at submission is left, and what it finds changed the next list that
    // samples the texture uploads (a frame late where every list of the
    // frame was recorded before that check).
    // LOCAL: not for a video's picture planes (`guard_view` false). Their
    // check at submission finds the frame the decoder wrote since, but the
    // copy came only with the next list that samples the plane: three
    // frames later in the video's ring of three, and the brightness and
    // colour planes each on their own turn, so the intro showed colour
    // ghosts and pictures from earlier (r_avm23, the user's recording).
    // With the copy recorded here, it takes what that check puts in the
    // staging buffer at this list's submission.
    if staging.guard_view && staging.uploaded.load(Relaxed) && !staging.dirty.load(Relaxed) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexSkipped, 1);
        list.defer_texture(staging);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::TexUploads, 1);
    if no_wait() && fill_unlocked() {
        let there = match picking {
            Some(there) if there != u64::MAX => there,
            _ => mapped_bytes(staging.memory, staging.read),
        };
        staging.expected.store(there, Relaxed);
    }
    const COPY_DEST: u32 = 0x400;
    // A texture cut from a block may lie where another did: what the card
    // holds of that one is done with before the first upload into this one.
    if crate::pool::on() && !staging.uploaded.load(Relaxed) {
        let aliasing = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResourceAfter: unsafe { std::mem::transmute_copy(texture) },
                }),
            },
        };
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[aliasing]) };
    }
    // Its memory, taken again if it was let go: the copies read it when the
    // list runs, after the check below detiles into it. It stays while the
    // deferred refresh below holds `staging`, until the list is reset (it
    // is let go only while no list holds the staging).
    let Some(room) = staging.room() else {
        once!("no staging memory for a texture's upload");
        return;
    };
    crate::list::ensure_state_as(list, resource, COPY_DEST, crate::list::Use::Upload);
    // Detiled on the card ([`card`]): here, ahead of the copies, which
    // read the card's buffer then.
    let (source, base) = match &staging.card {
        Some(card) if card::record(list, &room.buffer, room.base, card) => (card::source(card), 0),
        // (Not recorded: no shader, which a staging buffer of the card's
        // way is never made without.)
        Some(_) => return,
        None => (&room.buffer, room.base),
    };
    // (Skipped on the card if a list submitted ahead wrote the texture on the
    // host, [`guard_upload`]; the detiling above is not.)
    let guarded = guard_upload(list, resource);
    for (i, footprint) in staging.footprints.iter().enumerate() {
        #[cfg(feature = "diagnostics")]
        {
            let f = footprint.Footprint;
            // SAFETY: live resources.
            let (gpu, d) = unsafe { (source.GetGPUVirtualAddress(), texture.GetDesc()) };
            let len = u64::from(f.RowPitch) * u64::from(staging.rows[i]) * u64::from(f.Depth);
            list.note_read(
                || {
                    format!(
                        "texture upload {resource:?} ({}x{}x{} f{} mips {}) sub {i} of {} from staging {gpu:#x}+{:#x}: offset {:#x} {}x{}x{} pitch {}",
                        d.Width,
                        d.Height,
                        d.DepthOrArraySize,
                        d.Format.0,
                        d.MipLevels,
                        staging.footprints.len(),
                        staging.size,
                        base + footprint.Offset,
                        f.Width,
                        f.Height,
                        f.Depth,
                        f.RowPitch
                    )
                },
                (gpu + base + footprint.Offset, len),
            );
        }
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: staging.first - staging.level0 + i as u32,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: base + footprint.Offset,
                    ..*footprint
                },
            },
        };
        // SAFETY: an open list; both locations name live resources.
        unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    if guarded {
        unguard_upload(list);
    }
    if let Some(card) = &staging.card {
        card::copied(list, card);
    }
    // When the list is submitted, its copy takes what the staging buffer
    // holds by then: noted before the check below, which sets `dirty`
    // again if it detiles (the next list then uploads once more).
    {
        let staging = staging.clone();
        list.defer_host(move || {
            staging.uploaded.store(true, Relaxed);
            staging.dirty.store(false, Relaxed);
        });
    }
    // A host copy that took the place of one with fewer levels: the slots
    // that show that one are made again once this upload has run.
    if staging.first == staging.level0 && copy.grown.swap(false, Relaxed) {
        let start = staging.memory as u64;
        list.defer_host(move || crate::descriptor::host::levels_changed_after(start));
    }
    let noted = staging.clone();
    // Levels on demand (`crate::tiles`): after the check below, in the
    // order of this list's steps, and before the list is executed, the
    // levels the staging buffer holds as the title's are given the card's
    // memory if they have none. The list copies every level, so each one
    // given here is written whole by it (the rest are copies into no
    // memory, which the card drops).
    let on_demand = if staging.on_demand { crate::resource::host_tiled(resource) } else { None };
    let Some(on_demand) = on_demand else {
        // Once per submission however many of its lists sample the texture.
        list.defer_texture(staging);
        // Then what the list's copy puts in the host copy is known.
        list.defer_host(move || noted.note_held());
        return;
    };
    list.defer_texture(staging.clone());
    list.defer_host(move || {
        let waiting = on_demand.uploaded(staging.detiled.load(Relaxed), staging.memory as u64);
        staging.waiting.store(if waiting { crate::host::moment().max(1) } else { 0 }, Relaxed);
        // A texture picked by index has no staging buffer after this
        // upload: its slots are made due again by the texture pass.
        if waiting {
            crate::descriptor::host::levels_waiting(staging.memory as u64);
        }
    });
}

/// Levels on demand: the levels a list claimed for its zeros
/// (`crate::tiles::Tiled::claim`), held by the list's submission-time
/// step. A list that is reset without having been submitted gives the
/// claim up, or the next list that writes those levels would send no zeros
/// and what its write does not cover would be what the tiles' last owner
/// left.
struct Claimed {
    on_demand: crate::resource::OnDemand,
    fresh: u32,
    ran: std::sync::atomic::AtomicBool,
}

impl Drop for Claimed {
    fn drop(&mut self) {
        if self.fresh != 0
            && !*self.ran.get_mut()
            && let Some(tiled) = self.on_demand.tiled()
        {
            tiled.unclaim(self.fresh);
        }
    }
}

/// Records copies of zeros into every subresource of `texture`, which is in
/// the copy destination state.
pub(crate) fn zeros(list: &HostList, host: &crate::host::Host, texture: &ID3D12Resource) {
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize) };
    let count = u32::from(d.MipLevels) * layers;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut bytes = 0u64;
    // SAFETY: outputs for `count` subresources.
    unsafe {
        host.device
            .GetCopyableFootprints(&d, 0, count, 0, Some(footprints.as_mut_ptr()), None, None, Some(&mut bytes));
    }
    if bytes == 0 || bytes == u64::MAX {
        return;
    }
    let Some((buffer, data)) = list.upload(host, bytes) else {
        return;
    };
    // SAFETY: a mapped buffer of `bytes` bytes, just made.
    unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above; the list holds the buffer until it is reset.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        // SAFETY: an open list; both locations name live resources.
        unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

/// Levels on demand (`crate::tiles`): the card itself is about to write
/// title texture `resource` in `list` (a copy or a resolve into level
/// `level`, or into every level). If its host copy `texture` was made
/// without memory, the levels written get theirs when the list is
/// submitted, ahead of it on the queue; the ones that have none yet are
/// first written with zeros, here in the same list, so that what the
/// card's write does not cover is not what the tiles' last owner left.
/// To be called before the list is brought to the state of that write.
/// shortcut: two lists that write the same new level, submitted in the
/// other order than recorded, lose the first one's write under the zeros
/// of the other; so does an upload recorded and not yet submitted.
pub(crate) fn card_writes(list: &HostList, resource: This, texture: &ID3D12Resource, level: Option<u32>) {
    let Some(on_demand) = crate::resource::host_tiled(resource) else {
        return;
    };
    let Some(tiled) = on_demand.tiled() else {
        return;
    };
    let levels = match level {
        Some(level) => tiled.with_level(level),
        None => tiled.every_level(),
    };
    if levels == 0 {
        return;
    }
    let fresh = tiled.claim(levels);
    // Of them, the ones whose zeros could not be recorded.
    let mut unzeroed = if host().is_none() { fresh } else { 0 };
    if fresh != 0
        && let Some(host) = host()
    {
        const COPY_DEST: u32 = 0x400;
        crate::list::ensure_state_as(list, resource, COPY_DEST, crate::list::Use::Upload);
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        for level in (0..u32::from(d.MipLevels).min(32)).filter(|&level| fresh & (1u32 << level) != 0) {
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes = 0u64;
            // SAFETY: outputs for one subresource.
            unsafe {
                host.device
                    .GetCopyableFootprints(&d, level, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes));
            }
            let Some((buffer, data)) = list.upload(host, bytes) else {
                // (With the levels that share its tiles, if it is one of
                // the small ones.)
                unzeroed |= tiled.with_level(level);
                continue;
            };
            // SAFETY: a mapped buffer of `bytes` bytes, just made.
            unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: level },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above; the list holds the buffer until it is reset.
                pResource: unsafe { std::mem::transmute_copy(&buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            // SAFETY: an open list; both locations name live resources.
            unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        }
    }
    // A new level without its zeros gets no tiles from this list: the
    // card's write into it is lost (the level reads zeros, as before the
    // write), which is less wrong than a part write over what the tiles'
    // last owner left. The next list that writes it claims it again.
    unzeroed &= fresh;
    if unzeroed != 0 {
        tiled.unclaim(unzeroed);
    }
    let levels = levels & !unzeroed;
    if levels == 0 {
        return;
    }
    let memory = crate::resource::texture_memory(resource).map_or(0, |(memory, _)| memory as u64);
    let step = Claimed {
        on_demand,
        fresh: fresh & !unzeroed,
        ran: std::sync::atomic::AtomicBool::new(false),
    };
    list.defer_host(move || {
        step.ran.store(true, std::sync::atomic::Ordering::Relaxed);
        step.on_demand.card_wrote(levels, memory);
    });
}

impl Staging {
    /// The staging buffer's memory, taken now if it has none (`None` if
    /// none can be had).
    fn room(&self) -> Option<Arc<StagingMemory>> {
        let mut room = self.room.lock().unwrap_or_else(|e| e.into_inner());
        if room.is_none() {
            *room = StagingMemory::new(self.bytes, wb_staging()).map(Arc::new);
        }
        room.clone()
    }

    /// The bytes of memory it has now.
    fn room_bytes(&self) -> u64 {
        self.room.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |m| m.bytes)
    }

    /// Whether its memory may go: it has some, the host texture holds what
    /// it holds (uploaded and not detiled since), the texture has stayed
    /// so for `ms` and four frames, and no later upload reads it again
    /// (levels on demand re-upload from it; a video plane is uploaded at
    /// every check).
    fn room_idle(&self, ms: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.uploaded.load(Relaxed)
            && !self.dirty.load(Relaxed)
            && !self.on_demand
            && self.guard_view
            && self.waiting.load(Relaxed) == 0
            // A large one (more than half a block of the pool's: a buffer of
            // its own, made on the submitting thread when taken again) waits
            // six times as long, so that a texture that changes now and then
            // does not make it over and over.
            && crate::host::long_ago(self.detiled_at.load(Relaxed), if self.bytes > 8 << 20 { ms * 6 } else { ms }, 4)
            && self.room.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Lets go of its memory. Only with no list holding it (the table
    /// alone does, under its lock): nothing has recorded a copy from it
    /// that has not run, and nothing detiles into it meanwhile.
    fn let_room_go(&self) {
        *self.room.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Levels on demand: what says, beside the mapping, which levels of
    /// the texture are the title's now. First the lowest level a live view
    /// of the texture shows (0 without a view that says): the title's own
    /// word, a texture it holds from level 3 on is viewed from level 3.
    /// Then where the next texture placed in this one's span starts, in
    /// bytes from this one's start (`u64::MAX`: none does): for a texture
    /// viewed from level 0 although a neighbour sits where its large
    /// levels would be.
    fn judgement(&self) -> [u64; 2] {
        let start = self.memory as u64;
        let first = crate::descriptor::host::first_viewed(start).map_or(0, u64::from);
        let limit = crate::descriptor::host::next_start(start, start.saturating_add(self.layout.size))
            .map_or(u64::MAX, |at| at - start);
        [first, limit]
    }

    /// What [`Staging::judgement`] said at the last detiling.
    fn judged(&self) -> [u64; 2] {
        use std::sync::atomic::Ordering::Relaxed;
        [self.judged[0].load(Relaxed), self.judged[1].load(Relaxed)]
    }

    /// Levels on demand: the levels that are the title's now, a bit a
    /// level. A level is held if no view starts above it, its bytes end
    /// before the next texture starts, and all of them are mapped. The
    /// smallest levels share the texture's first block and are held
    /// together. (The console layout: that block first, then the other
    /// levels from the smallest up, level 0 last:
    /// `victory_formats::texture::Layout`.) A texture this cannot tell
    /// the levels of holds them all.
    fn held_levels(&self, [first, limit]: [u64; 2]) -> u32 {
        let mips = &self.layout.mips;
        if self.layout.slices != 1 || mips.is_empty() || mips.len() > 32 {
            return u32::MAX;
        }
        let tail = (self.layout.first_tail_mip as usize).min(mips.len());
        let there = |from: u64, to: u64| {
            to > from && to <= limit && committed(self.memory.wrapping_add(from as usize), (to - from) as usize)
        };
        let mut held = 0u32;
        for (level, m) in mips.iter().enumerate().take(tail) {
            let end = if level == 0 { self.layout.slice_size } else { mips[level - 1].offset };
            if level as u64 >= first && there(m.offset, end) {
                held |= 1 << level;
            }
        }
        if tail < mips.len() && there(0, self.layout.alignment.min(self.layout.slice_size)) {
            for level in tail..mips.len() {
                if level as u64 >= first {
                    held |= 1 << level;
                }
            }
        }
        held
    }

    /// Forgets what the staging buffer was last filled from: the next
    /// refresh detiles anew, whether the memory changed or not.
    fn forget(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Last::default();
    }

    /// The title memory the texture is read from: address and bytes.
    pub(crate) fn memory(&self) -> (usize, usize) {
        (self.memory as usize, self.read)
    }

    /// The title's level and the array slice of the staging buffer's part
    /// `i`.
    fn part(&self, i: usize) -> (u32, u32) {
        let mips = self.mips - self.first;
        (self.first + i as u32 % mips, i as u32 / mips)
    }

    /// The host copy holds what the staging buffer was filled from
    /// ([`unchanged`]); with `VICTORY_SHOW_MAPPED`, from which level on it
    /// holds the title's bytes ([`mapped_mip_next`]).
    fn note_held(&self) {
        let hash = {
            let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            // ([`skip_hash`]: detiled since, from bytes not hashed.)
            if last.unhashed { None } else { last.hash }
        };
        *self.holds.content.lock().unwrap_or_else(|e| e.into_inner()) = hash.map(|hash| (self.first, hash));
        // `VICTORY_SHOW_MAPPED`: the first level this upload found mapped;
        // once it has run, the texture's views start there.
        let mip = self.mapped_mip.load(std::sync::atomic::Ordering::Relaxed);
        if !self.follow_mapped_mips || mip == u32::MAX {
            return;
        }
        let changed = self.holds.submitted_mip.fetch_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |previous| mapped_mip_next(previous, mip, self.first),
        );
        if changed.is_ok() {
            crate::descriptor::host::mapped_mip_uploaded(self.memory as u64, self.holds.clone(), mip);
        }
    }

    /// With `follow_mapped_mips`: notes the first level (from `first` on,
    /// to the tail) all of whose memory and the smaller levels' is mapped
    /// now, for [`Staging::note_held`] (`u32::MAX`: none). Asked by level: a
    /// count of mapped bytes over the whole span can count pages past a hole.
    fn note_mapped_mip(&self) {
        if !self.follow_mapped_mips {
            return;
        }
        let last = self.layout.first_tail_mip.max(self.first).min(self.mips - 1);
        let first = (self.first..=last).find(|&mip| committed(self.memory, self.layout.bytes_from(mip) as usize));
        self.mapped_mip.store(first.unwrap_or(u32::MAX), std::sync::atomic::Ordering::Relaxed);
    }

    /// Leave to read the first `size` bytes of the texture's memory in
    /// place (`crate::watch::title_memory_reading`; by range with
    /// `VICTORY_TEXTURE_SCOPED_REMAP`, `crate::watch::scoped_remap`).
    fn reading(&self, size: usize) -> crate::watch::Reading {
        let start = self.memory as usize;
        // (Always given when waited for; the lock for all is never wrong.)
        crate::watch::texture_reading(start, start.saturating_add(size), true).unwrap_or_else(crate::watch::title_memory_reading)
    }

    /// [`Staging::reading`] if it can be had at once.
    fn reading_now(&self, size: usize) -> Option<crate::watch::Reading> {
        let start = self.memory as usize;
        crate::watch::texture_reading(start, start.saturating_add(size), false)
    }

    /// Detiles the texture memory into the staging buffer if it changed
    /// since the last time (and is mapped at all).
    pub(crate) fn refresh(self: &Arc<Self>) {
        use std::sync::atomic::Ordering::Relaxed;
        let started = std::time::Instant::now();
        let _texture = crate::timeline::span("a texture's refresh");
        let read = self.refresh_now();
        let preparing = &crate::host::PREPARING;
        preparing[2].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        preparing[3].fetch_add(read as u64, Relaxed);
    }

    /// Returns the bytes of title memory read.
    fn refresh_now(self: &Arc<Self>) -> usize {
        let whole = std::time::Instant::now();
        let mut behind = None;
        let read = self.refresh_timed(&mut behind);
        if let Some(expect) = behind {
            let staging = Arc::clone(self);
            behind::queue(move || staging.look_behind(expect));
        }
        REFRESH_WAITS[3].fetch_add(whole.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        read
    }

    /// A turn hash handed to the look threads by a check ([`behind`]): the
    /// memory hashed in place, as the check would have under the same lock,
    /// and the result left for the next check.
    fn look_behind(&self, expect: Digest) {
        let size = self.read;
        let seen = 'seen: {
            let mapped = if no_wait() {
                self.reading_now(size)
            } else if exact_no_wait() {
                match self.reading_now(size) {
                    Some(mapped) => Some(mapped),
                    None => {
                        // Read whole through the kernel ([`exact_no_wait`]);
                        // waited for only if a page of it is away.
                        let read = with_read(size, |read| {
                            crate::host::read_into(self.memory, read).then(|| behind::hash_against(read, expect))
                        });
                        if let Some(seen) = read {
                            exact_counted(3);
                            break 'seen seen;
                        }
                        exact_counted(1);
                        Some(self.reading(size))
                    }
                }
            } else {
                Some(self.reading(size))
            };
            match mapped {
                Some(_mapped) if committed(self.memory, size) && !in_books(self.memory, size) => {
                    // SAFETY: committed memory of the texture's layout size,
                    // and it stays committed while `_mapped` is held.
                    let tiled = unsafe { std::slice::from_raw_parts(self.memory, size) };
                    behind::hash_against(tiled, expect)
                }
                _ => behind::Seen::Unread,
            }
        };
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let last = &mut *last;
        let hash = if last.unhashed { None } else { last.hash };
        behind::landed(&mut last.behind, hash, expect, seen);
    }

    /// `behind`: the hash a turn hash handed to the look threads compares
    /// with ([`behind`]).
    fn refresh_timed(&self, behind: &mut Option<Digest>) -> usize {
        let size = self.read;
        let start = self.memory as usize;
        let mut last = waited(0, || self.last.lock().unwrap_or_else(|e| e.into_inner()));
        let last = &mut *last;
        let alone = self.once.load(std::sync::atomic::Ordering::Relaxed);
        if alone && last.hash.is_some() {
            return 0;
        }
        // (`VICTORY_TEXTURE_ASK_SCRATCH`: the pages in the thread's buffer,
        // a list of its own only when something was written since.)
        let lean = ask_scratch();
        if !alone && lean {
            let asked = last.asked;
            let answer = waited(1, || {
                crate::watch::with_writes(start, start + size, false, |now, written| {
                    let unwritten = asked != 0 && written.iter().all(|&(_, w)| w <= asked);
                    (now, (!unwritten).then(|| written.to_vec()))
                })
            });
            match answer {
                Some((_, None)) => return 0,
                Some((now, Some(written))) => {
                    let before = std::mem::replace(&mut last.asked, now);
                    return self.refresh_watched(last, before, &written);
                }
                None => {}
            }
        }
        if !alone && !lean && let Some((now, written)) = waited(1, || crate::watch::writes(start, start + size, false)) {
            if last.asked != 0 && written.iter().all(|&(_, w)| w <= last.asked) {
                return 0;
            }
            let before = std::mem::replace(&mut last.asked, now);
            return self.refresh_watched(last, before, &written);
        }
        // View memory has no write-watch, and a texture there was hashed
        // whole at every check: 229 MB and 51 ms a frame in a gameplay view
        // where two textures change (run 58). It is guarded now, as buffers
        // in view memory are: a write of the title's to it faults once and
        // is noted, a mapping is announced by the runtime. While neither
        // happened the texture is as it was. What the guard cannot see (a
        // write to the same pages through another view) is still found by
        // the hash, which is taken every eighth frame only, by the
        // texture's address, so the textures take turns.
        // `VICTORY_TEXTURE_GUARD=0` hashes at every check, as before.
        static GUARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        // The guard saw no write: a change the hash finds came another way.
        let mut blind = false;
        // The guard saw a write since the last check ([`partial_written`]).
        let mut seen = false;
        // Why it is hashed, if it is ([`HASHED_WHY`]): the others unless
        // the guard says otherwise below.
        let mut why = 4;
        // Detiled without a hash first ([`skip_hash`]).
        let mut skip = false;
        if !alone
            && self.guard_view
            && *GUARD.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_GUARD").is_none_or(|v| v != "0"))
            && let Some((now, unwritten_since)) = waited(1, || {
                // Only whether a page was written since the last look:
                // with `VICTORY_TEXTURE_ASK_SCRATCH`, read from the thread's
                // buffer, no list made.
                let asked = last.asked;
                if lean {
                    crate::watch::with_writes(start, start + size, true, |now, written| (now, written.iter().all(|&(_, w)| w <= asked)))
                } else {
                    crate::watch::writes(start, start + size, true).map(|(now, written)| (now, written.iter().all(|&(_, w)| w <= asked)))
                }
            })
        {
            let first = last.asked == 0;
            let unwritten = !first && unwritten_since;
            last.asked = now;
            let frame = crate::frame::current();
            let turn = frame
                .wrapping_add((start >> 16) as u64)
                .is_multiple_of(turn_every(last.turn_backoff));
            // A texture starts hot: one written that way from its first
            // frames on changes before the hash has ever caught it. With
            // `VICTORY_TEXTURE_START_HOT=0` cold, on its turns ([`start_hot`]).
            if last.hot_until == 0 {
                let starts_hot = start_hot();
                last.hot_until = first_hot_until(frame, starts_hot);
                if starts_hot {
                    last.still_since = frame;
                }
            }
            // Its blind hash this frame found no change ([`blind_once`]):
            // passed over before anything below is noted of this check.
            if blind_still_this_frame(unwritten, last.behind == behind::Behind::Found, last.blind_still, frame)
                && blind_once()
            {
                #[cfg(feature = "diagnostics")]
                BLIND_ONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return 0;
            }
            let mut hot = hot_textures() && frame < last.hot_until;
            // Cooled ([`cool`]): hashed at its first check of the frame only.
            if hot && unwritten && cool() && frame >= last.still_since.saturating_add(cool_frames()) {
                if last.cool_hashed == frame + 1 {
                    hot = false;
                    switched(1, 1);
                } else {
                    last.cool_hashed = frame + 1;
                }
            }
            // (Its turn this frame was had already.)
            let turn = turn && !(turn_once() && unwritten && last.turn_hashed == frame + 1);
            // Looked at on its turn alone: the next turn comes later, unless
            // this one finds a change ([`Staging::found_blind`]).
            if unwritten && turn && !hot && last.turn_hashed != frame + 1 {
                last.turn_backoff = turn_backed_off(last.turn_backoff);
            }
            // Its turn hash behind the submitting thread ([`behind`]); with
            // the switch off and no look under way, as below.
            let found = last.behind == behind::Behind::Found;
            if behind::on() || last.behind != behind::Behind::Idle {
                let known = if last.unhashed { None } else { last.hash };
                match behind::look(&mut last.behind, behind::on(), unwritten, turn, hot, !through_copy(), known) {
                    behind::Look::Skip => return 0,
                    behind::Look::Behind(expect) => {
                        *behind = Some(expect);
                        last.turn_hashed = frame + 1;
                        return 0;
                    }
                    behind::Look::Read => {}
                }
            } else if unwritten && !turn && !hot {
                return 0;
            }
            if unwritten && turn {
                last.turn_hashed = frame + 1;
            }
            blind = unwritten;
            seen = !unwritten && partial_written();
            why = if !unwritten {
                1
            } else if turn || found {
                2
            } else {
                3
            };
            if skip_hash() {
                skip = (!unwritten && !first) || (last.changed_run >= SKIP_AFTER && last.skipped < SKIP_EVERY);
            }
        }
        // From here on the texture's memory may be read in place. Held until
        // that read is done: the runtime changes what title memory shows
        // only with this taken alone, so what `committed` finds mapped
        // stays mapped (see `crate::watch::title_memory_reading`; without
        // it a page went between the asking and the read in runs 71 and
        // 74).
        let mapped = if no_wait() {
            // Not waited for: while the runtime remaps title memory the
            // texture is read through the kernel instead, whole or not at
            // all (`no_wait`).
            let Some(mapped) = self.reading_now(size) else {
                let known = last.hash;
                let read = self.refresh_unlocked(last, size);
                // ([`blind_once`]: as `judge` notes it.)
                if last.hash != known {
                    last.blind_still = 0;
                } else if blind && read > 0 && known.is_some() {
                    last.blind_still = crate::frame::current().wrapping_add(1);
                }
                return read;
            };
            mapped
        } else if exact_no_wait() {
            // Not waited for while it can be read whole through the kernel
            // (`exact_no_wait`).
            match self.reading_now(size) {
                Some(mapped) => mapped,
                None => match self.refresh_exact_unlocked(last, size, why, blind, skip) {
                    Some(read) => return read,
                    None => waited(2, || self.reading(size)),
                },
            }
        } else {
            waited(2, || self.reading(size))
        };
        // Where the bytes are copied first, let go of as soon as they are
        // ([`short_remap_lock`]).
        let mut mapped = Some(mapped);
        let short = short_remap_lock() && !self.on_demand;
        let copied = |mapped: &mut Option<crate::watch::Reading>| {
            if short && mapped.take().is_some() {
                short_counted();
            }
        };
        if !committed(self.memory, size) {
            // Partly mapped: a streamed texture with only some mips' pages
            // there, the usual state while it streams in. Read through the
            // copy, which stands unmapped pages (zeros), and upload what
            // is there; nothing at all mapped changes nothing.
            // shortcut: read again at most every 30 frames while the guards
            // see no write ([`partial_due`]): a change they miss shows up
            // to 30 frames late.
            let frame = crate::frame::current();
            if !partial_due(last.partial, frame, seen) {
                if seen {
                    // Read in the next frame: the write is not forgotten.
                    last.asked = 0;
                }
                return 0;
            }
            last.partial = Some(frame);
            HASHED_WHY[0].fetch_add(size as u64, std::sync::atomic::Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
            let changed = with_read(size, |read| {
                crate::host::copy_mapped(read.as_mut_ptr(), self.memory, size, false);
                copied(&mut mapped);
                let hash = digest(read);
                let unhashed = std::mem::take(&mut last.unhashed);
                if last.hash == Some(hash) && !unhashed {
                    return false;
                }
                last.hash = Some(hash);
                if quick::all_zero(read) {
                    return false;
                }
                if !self.detile(read) {
                    // No memory to detile into: forgotten, so that the next check
                    // looks at it again.
                    last.forget();
                }
                true
            });
            #[cfg(feature = "diagnostics")]
            if changed {
                crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
            }
            if changed && blind {
                self.found_blind(last);
            }
            return size;
        }
        // (A texture with pages in views the runtime keeps in its books
        // alone, `VICTORY_SOFT_VIEWS`, has no memory to read in place: its
        // bytes come from the pages, through the copy. `mapped` is held: no
        // view becomes one of those before the read in place below is done.)
        if through_copy() || in_books(self.memory, size) {
            return with_title(self.memory, size, |tiled| {
                copied(&mut mapped);
                self.judge(last, tiled, why, blind, skip)
            });
        }
        // SAFETY: committed memory of the texture's layout size, and it
        // stays committed while `mapped` is held (to the end: read in place,
        // nothing is copied to let go of it after).
        let tiled = unsafe { std::slice::from_raw_parts(self.memory, size) };
        let read = self.judge(last, tiled, why, blind, skip);
        drop(mapped);
        read
    }

    /// A change the guard did not see: hashed at every check for a while,
    /// and its turns every [`hash_every`] frames again ([`turn_max`]).
    fn found_blind(&self, last: &mut Last) {
        last.turn_backoff = 0;
        // Hashed at its next check again ([`blind_once`]).
        last.blind_still = 0;
        if hot_textures() {
            let frame = crate::frame::current();
            last.hot_until = frame + blind_hot_frames();
            last.still_since = frame;
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexHot, 1);
        }
    }

    /// Hashes `tiled`, the texture's memory, and detiles it if it changed
    /// since the last time: `why`, for [`HASHED_WHY`]; `blind`, no write was
    /// seen to it; `skip`, detiled without a hash ([`skip_hash`]). Returns
    /// the bytes read.
    fn judge(&self, last: &mut Last, tiled: &[u8], why: usize, blind: bool, skip: bool) -> usize {
        let size = tiled.len();
        if skip {
            switched(0, 1);
            // (Detiled as changed: hashed at its next check again, [`blind_once`].)
            last.blind_still = 0;
            // A seen write: what the memory holds now is not known. A
            // changer: the hash stays the last one taken, for the next.
            if !blind {
                last.hash = None;
            }
            last.unhashed = true;
            last.skipped += 1;
            if blind {
                self.found_blind(last);
            }
            if !self.detile(tiled) {
                last.forget();
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
            return size;
        }
        HASHED_WHY[why].fetch_add(size as u64, std::sync::atomic::Ordering::Relaxed);
        let hash = digest(tiled);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
        let known = last.hash;
        // (Without `skip_hash` the buffer always holds what `hash` is of.)
        let unhashed = std::mem::take(&mut last.unhashed);
        last.skipped = 0;
        if known == Some(hash) {
            last.changed_run = 0;
            if blind {
                // (Noted with the switch off as well: it may be turned on.)
                last.blind_still = crate::frame::current().wrapping_add(1);
            }
            if unhashed && !self.detile(tiled) {
                last.forget();
            }
            if unhashed {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
            }
            return size;
        }
        last.hash = Some(hash);
        // A change, seen or not: hashed at its next check again ([`blind_once`]).
        last.blind_still = 0;
        if known.is_some() {
            last.changed_run = last.changed_run.saturating_add(1);
        }
        if blind && !(unhashed && known.is_none()) {
            self.found_blind(last);
        }
        if !self.detile(tiled) {
            // No memory to detile into: forgotten, so that the next check
            // looks at it again.
            last.forget();
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
        size
    }

    /// A refresh of write-watched memory some page of which was written
    /// since the asking `before` (0: never asked): the texture read whole
    /// and detiled whole, or with [`partial`] only where the pages written
    /// since `before` lie. Read through the copy, which stands unmapped
    /// pages (memory of big pools is too slow to ask page by page), or with
    /// [`in_place_read`] in place when all of it is mapped.
    fn refresh_watched(&self, last: &mut Last, before: u64, written: &[(usize, u64)]) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let size = self.read;
        let start = self.memory as usize;
        let now = last.asked;
        let fills = self.fills.load(Relaxed);
        // (Only over memory still held: memory let go and taken again does not
        // hold the last detiling the written blocks go on top of; the
        // sweep lets it go only while no refresh holds the staging.)
        let pages: Option<Vec<usize>> = (partial() && !self.on_demand && before != 0 && last.watched == (before, fills) && self.room_bytes() > 0)
            .then(|| written.iter().filter(|&&(_, w)| w > before).map(|&(page, _)| page).collect());
        let detile = |tiled: &[u8]| match &pages {
            Some(pages) => self.detile_written(tiled, pages),
            None => self.detile(tiled),
        };
        let reading = if !in_place_read() {
            None
        } else if no_wait() {
            self.reading_now(size)
        } else if exact_no_wait() {
            // Not waited for ([`exact_no_wait`]): while the runtime remaps,
            // read through the copy below, as with `in_place_read` off.
            let reading = self.reading_now(size);
            if reading.is_none() {
                exact_counted(2);
            }
            reading
        } else {
            Some(waited(2, || self.reading(size)))
        };
        if let Some(_mapped) = reading.filter(|_| committed(self.memory, size) && !in_books(self.memory, size)) {
            switched(6, 1);
            // SAFETY: committed memory of the texture's layout size, and it
            // stays committed while `_mapped` is held.
            if !detile(unsafe { std::slice::from_raw_parts(self.memory, size) }) {
                last.forget();
            }
        } else if !with_read(size, |read| {
                match &pages {
                    // Only the bytes the blocks those pages touch hold (the
                    // detiling reads no others); the rest of the buffer is
                    // what another texture left.
                    Some(pages) => {
                        for (from, to) in page_reads(pages, start, size, reach(&self.layout)) {
                            // SAFETY: inside the read buffer and the
                            // texture's memory.
                            crate::host::copy_mapped(unsafe { read.as_mut_ptr().add(from) }, self.memory.wrapping_add(from), to - from, false);
                            switched(3, (to - from) as u64);
                        }
                    }
                    None => crate::host::copy_mapped(read.as_mut_ptr(), self.memory, size, false),
                }
                detile(read)
            }) {
            last.forget();
        }
        if pages.is_some() {
            switched(2, 1);
        }
        last.watched = (now, self.fills.load(Relaxed));
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexWatched, size as u64);
        size
    }

    /// A refresh that would wait while the runtime remaps title memory
    /// ([`exact_no_wait`]): the texture read whole through the kernel, which
    /// needs no lock and fails if a page of it is not there; read, it is what
    /// title memory holds now, as a read in place under the lock would be,
    /// and judged as that would be ([`Staging::judge`]: `why`, `blind`,
    /// `skip` as there). `Some(bytes read)`, or `None` if a page was away:
    /// then the refresh waits for the lock as before.
    fn refresh_exact_unlocked(&self, last: &mut Last, size: usize, why: usize, blind: bool, skip: bool) -> Option<usize> {
        let read = with_read(size, |read| {
            crate::host::read_into(self.memory, read).then(|| self.judge(last, read, why, blind, skip))
        });
        exact_counted(usize::from(read.is_none()));
        read
    }

    /// A refresh while the runtime is remapping title memory ([`no_wait`]):
    /// the texture is read through the kernel, which fails if a page of it
    /// is not there at this moment. Then a staging buffer that was filled
    /// before keeps what it holds and the texture is looked at again at its
    /// next refresh (what was learnt about writes to it is forgotten, so
    /// that it is not passed over as unwritten); one never filled takes the
    /// pages that are there ([`Staging::fill`]). Returns the bytes read.
    fn refresh_unlocked(&self, last: &mut Last, size: usize) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let read = with_read(size, |read| {
            if !crate::host::read_into(self.memory, read) {
                return false;
            }
            let hash = digest(read);
            if last.hash != Some(hash) {
                last.hash = Some(hash);
                if !self.detile(read) {
                    // No memory to detile into: forgotten, so that the next check
                    // looks at it again.
                    last.forget();
                }
            }
            true
        });
        if read {
            UNLOCKED[0].fetch_add(1, Relaxed);
            size
        } else if last.hash.is_none() && fill_unlocked() {
            self.fill(last, size)
        } else {
            UNLOCKED[1].fetch_add(1, Relaxed);
            last.asked = 0;
            0
        }
    }

    /// The first filling of the staging buffer while the runtime is
    /// remapping title memory, of a texture not all of which can be read:
    /// with the pages that are there, zeros for the others, as a partly
    /// mapped texture is filled under the lock. Pages that are away only
    /// for the moment of a change (the runtime unmaps the rest of a view to
    /// change one page of it) are read when that change is over. If less
    /// was read than was mapped when the upload was recorded, or is mapped
    /// now, the texture's slots are looked at again.
    fn fill(&self, last: &mut Last, size: usize) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let start = self.memory as u64;
        let mut there = 0;
        let got = with_read(size, |read| {
            let mut got = 0;
            for _ in 0..4 {
                got = crate::host::read_there(self.memory, read) as u64;
                there = mapped_bytes(self.memory, size);
                if got >= there.max(self.expected.load(Relaxed)) {
                    break;
                }
                crate::watch::change_over();
            }
            if got != 0 {
                last.hash = Some(digest(read));
                if !self.detile(read) {
                    // No memory to detile into: forgotten, so that the next check
                    // looks at it again.
                    last.forget();
                }
            }
            got
        });
        last.partial = Some(crate::frame::current());
        UNLOCKED[2].fetch_add(1, Relaxed);
        if got < there.max(self.expected.load(Relaxed)) {
            UNLOCKED[3].fetch_add(1, Relaxed);
            last.asked = 0;
            crate::descriptor::host::read_short(start);
        } else {
            crate::descriptor::host::read_all(start);
        }
        size
    }

    /// Detiles `tiled` (the texture's memory) into the staging buffer;
    /// whether it could (`false`: no staging memory could be had, and the
    /// caller forgets what it noted of the texture, [`Last::forget`]).
    fn detile(&self, tiled: &[u8]) -> bool {
        // Taken again if it was let go (under the lock of what was last
        // detiled, which every detiling holds).
        let Some(room) = self.room() else {
            once!("no staging memory to detile a texture into");
            return false;
        };
        self.fills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        self.detiled_at.store(crate::host::moment(), std::sync::atomic::Ordering::Relaxed);
        self.note_mapped_mip();
        if let Some(card) = &self.card {
            // SAFETY: the staging memory's mapping, of `card.raw` bytes,
            // written only here, under `last`'s lock.
            unsafe { card::stage(card, room.data, tiled) };
            return true;
        }
        let started = self.card_asked.then(std::time::Instant::now);
        self.detile_here(&room, tiled);
        if let Some(started) = started {
            card::detiled_on_pc(started.elapsed().as_nanos() as u64);
        }
        true
    }

    /// [`Staging::detile`] on the PC, into `room`.
    fn detile_here(&self, room: &StagingMemory, tiled: &[u8]) {
        // (A plain read when it is what it was: an A/B's turn reaches the
        // next texture detiled.)
        victory_formats::texture::set_detile_bands(detile_bands());
        // Levels on demand: which levels are the title's is judged here,
        // once, for what the staging buffer holds from now on. The step
        // that gives levels their memory goes by this answer.
        let held = if self.on_demand {
            use std::sync::atomic::Ordering::Relaxed;
            let judged = self.judgement();
            self.judged[0].store(judged[0], Relaxed);
            self.judged[1].store(judged[1], Relaxed);
            let held = self.held_levels(judged);
            self.detiled.store(held, Relaxed);
            held
        } else {
            u32::MAX
        };
        #[cfg(feature = "diagnostics")]
        if quick::all_zero(tiled) {
            tracing::debug!(
                memory = ?self.memory,
                desc = ?self.layout.desc,
                "a sampled texture's memory is all zero (not streamed yet, or a failed BCPack read)"
            );
        }
        // In pieces for the helpers ([`pieces`]): the subresources' parts.
        let cut = pieces() && self.bytes >= PIECES_FROM;
        let mut bands = Vec::new();
        for (i, (footprint, &rows)) in self.footprints.iter().zip(&self.rows).enumerate() {
            let (mip, slice) = self.part(i);
            let f = footprint.Footprint;
            let pitch = f.RowPitch as usize;
            // The last row of the last subresource is not padded to its pitch
            // (VIctory 4fc9d70): to the end of the buffer at most, where a
            // block of the pool goes on with another texture's.
            let len = (pitch * rows as usize * f.Depth as usize)
                .min(self.bytes.saturating_sub(footprint.Offset) as usize);
            // SAFETY: the subresource's part of the mapped staging buffer.
            let linear = unsafe {
                std::slice::from_raw_parts_mut(room.data.add(footprint.Offset as usize), len)
            };
            if mip < 32 && held & (1 << mip) == 0 {
                // Not the title's: zeros, not what lies in that memory.
                linear.fill(0);
                continue;
            }
            if cut {
                self.bands(i, len, pitch, &mut bands);
                continue;
            }
            if let Err(e) =
                self.layout
                    .detile(tiled, mip, slice, linear, pitch, pitch * rows as usize)
            {
                tracing::warn!(?e, mip, slice, "texture not detiled");
                return;
            }
        }
        if !bands.is_empty() {
            self.detile_pieces(room, tiled, bands);
        }
    }

    /// Where the staging buffer's part `i` lies: its offset, its bytes (as
    /// [`Staging::detile`] counts them), its row pitch and depth pitch.
    fn sub(&self, i: usize) -> (usize, usize, usize, usize) {
        let footprint = &self.footprints[i];
        let f = footprint.Footprint;
        let (pitch, rows) = (f.RowPitch as usize, self.rows[i] as usize);
        let len = (pitch * rows * f.Depth as usize).min(self.bytes.saturating_sub(footprint.Offset) as usize);
        (footprint.Offset as usize, len, pitch, pitch * rows)
    }

    /// [`pieces`]: part `i` (`len` bytes of rows `pitch` apart) as pieces:
    /// whole if small or deeper than one slice, else bands of rows of about
    /// [`PIECE`] bytes.
    fn bands(&self, i: usize, len: usize, pitch: usize, bands: &mut Vec<(usize, Option<(u32, u32)>)>) {
        let (mip, _) = self.part(i);
        let Some(m) = self.layout.mips.get(mip as usize) else {
            bands.push((i, None));
            return;
        };
        let n = len.div_ceil(PIECE).min(m.height as usize) as u32;
        if m.depth != 1 || n < 2 || pitch == 0 {
            bands.push((i, None));
            return;
        }
        let each = m.height.div_ceil(n);
        let mut from = 0;
        while from < m.height {
            let to = (from + each).min(m.height);
            bands.push((i, Some((from, to))));
            from = to;
        }
    }

    /// [`pieces`]: detiles the `bands` ([`Staging::bands`]) on the helper
    /// threads and this one; returns when all are done.
    fn detile_pieces(&self, room: &StagingMemory, tiled: &[u8], bands: Vec<(usize, Option<(u32, u32)>)>) {
        switched(4, 1);
        switched(5, bands.len() as u64);
        let me = std::ptr::from_ref(self) as usize;
        let (at, len, data) = (tiled.as_ptr() as usize, tiled.len(), room.data as usize);
        crate::shadow::wide_each(bands.len(), move |j| {
            // SAFETY: `wide_each` returns only once every call of this has
            // returned, so the staging buffer and `tiled` outlive them all;
            // `Staging` is shared between threads, and each band writes rows
            // of the staging buffer no other band writes.
            let (me, tiled) = unsafe { (&*(me as *const Staging), std::slice::from_raw_parts(at as *const u8, len)) };
            me.detile_band(data as *mut u8, tiled, bands[j]);
        });
    }

    /// [`pieces`]: one band of [`Staging::detile_pieces`].
    fn detile_band(&self, data: *mut u8, tiled: &[u8], (i, rows): (usize, Option<(u32, u32)>)) {
        let (mip, slice) = self.part(i);
        let (offset, len, pitch, depth_pitch) = self.sub(i);
        let height = self.layout.mips.get(mip as usize).map_or(0, |m| m.height);
        let (from, to) = match rows {
            Some((a, b)) if b == height => (a as usize * pitch, len),
            Some((a, b)) => (a as usize * pitch, (b as usize * pitch).min(len)),
            None => (0, len),
        };
        if from >= to {
            tracing::warn!(mip, slice, "texture band not detiled");
            return;
        }
        // SAFETY: the band's rows of the subresource's part of the mapped
        // staging buffer, which no other band writes.
        let linear = unsafe { std::slice::from_raw_parts_mut(data.add(offset + from), to - from) };
        let part = victory_formats::texture::Part { rows, written: None };
        if let Err(e) = self.layout.detile_part(tiled, mip, slice, linear, pitch, depth_pitch, part) {
            tracing::warn!(?e, mip, slice, "texture not detiled");
        }
    }

    /// [`partial`]: detiles of `tiled` (the texture's memory) only the
    /// elements of the blocks the 64 KiB pages `pages` (in order) touch,
    /// over what the staging buffer holds from the last detiling.
    fn detile_written(&self, tiled: &[u8], pages: &[usize]) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        // (Held: `refresh_watched` asks for this only then.)
        let Some(room) = self.room() else {
            once!("no staging memory to detile a texture into");
            return false;
        };
        self.fills.fetch_add(1, Relaxed);
        self.dirty.store(true, Relaxed);
        self.detiled_at.store(crate::host::moment(), Relaxed);
        let start = self.memory as usize;
        let written = |from: u64, to: u64| touches(pages, start + from as usize, start + to as usize);
        for i in 0..self.footprints.len() {
            let (mip, slice) = self.part(i);
            let (offset, len, pitch, depth_pitch) = self.sub(i);
            // SAFETY: the subresource's part of the mapped staging memory.
            let linear = unsafe { std::slice::from_raw_parts_mut(room.data.add(offset), len) };
            let part = victory_formats::texture::Part { rows: None, written: Some(&written) };
            if let Err(e) = self.layout.detile_part(tiled, mip, slice, linear, pitch, depth_pitch, part) {
                tracing::warn!(?e, mip, slice, "texture not detiled");
                return true;
            }
        }
        true
    }
}

/// [`partial`]: whether any of the write watch's pages `pages` (in order)
/// holds a byte of `[from, to)`.
fn touches(pages: &[usize], from: usize, to: usize) -> bool {
    const PAGE: usize = crate::watch::PAGE;
    let at = pages.partition_point(|&page| (page + 1) * PAGE <= from);
    pages.get(at).is_some_and(|&page| page * PAGE < to)
}

/// [`partial`]: how far before and after a written page the bytes a
/// detiling of the blocks it touches reads may lie: a block (they lie at
/// multiples of it from the texture's start), or for a linear layout a row
/// of its largest level.
fn reach(l: &victory_formats::texture::Layout) -> usize {
    if l.desc.swizzle == victory_formats::texture::Swizzle::LINEAR {
        l.mips.first().map_or(0, |m| m.pitch as usize * l.desc.element_bytes as usize).max(l.alignment as usize)
    } else {
        l.alignment as usize
    }
}

/// [`partial`]: what to read of a texture at `start` of `size` bytes for its
/// written pages `pages` (in order), from its start: each page's bytes and
/// [`reach`] more on each side, within the texture, none twice.
fn page_reads(pages: &[usize], start: usize, size: usize, reach: usize) -> Vec<(usize, usize)> {
    const PAGE: usize = crate::watch::PAGE;
    let mut reads: Vec<(usize, usize)> = Vec::new();
    for &page in pages {
        let from = (page * PAGE).saturating_sub(start).saturating_sub(reach);
        let to = ((page + 1) * PAGE).saturating_sub(start).saturating_add(reach).min(size);
        let from = from.max(reads.last().map_or(0, |r| r.1));
        if from < to {
            reads.push((from, to));
        }
    }
    reads
}

/// Lets go of a title texture's staging buffer (lists that recorded an
/// upload from it hold it until they have run); the next upload makes one
/// anew.
pub(crate) fn unstage(resource: This) {
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = map.as_mut() {
        map.remove(&(resource as usize));
    }
}

/// Where a staged title texture's memory is: address and bytes.
pub(crate) fn staged_memory(resource: This) -> Option<(u64, u64)> {
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let (at, len) = map.as_ref()?.get(&(resource as usize))?.memory();
    Some((at as u64, len as u64))
}

/// A fingerprint of the title memory `[at, at + len)`, never 0: of all of
/// it up to 48 KiB, else of 16 KiB at its start, its middle and its end
/// (a texture streams in whole mips; the small ones lie first). Read
/// through the kernel, so pages not there count as zeros.
pub(crate) fn fingerprint(at: u64, len: u64) -> u64 {
    const WINDOW: usize = 16 << 10;
    thread_local! {
        static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let len = len as usize;
    let mut print = 0u128;
    READ.with(|read| {
        let mut read = read.borrow_mut();
        read.resize(3 * WINDOW, 0);
        let mut take = |from: usize, bytes: usize| {
            read[..bytes].fill(0);
            crate::host::copy_mapped(read.as_mut_ptr(), (at as usize + from) as *const u8, bytes, false);
            print = print.rotate_left(37) ^ digest(&read[..bytes]).0;
        };
        if len <= 3 * WINDOW {
            take(0, len);
        } else {
            take(0, WINDOW);
            take((len / 2) & !0xfff, WINDOW);
            take(len - WINDOW, WINDOW);
        }
    });
    let first = (print as u64 ^ (print >> 64) as u64).to_le_bytes();
    u64::from_le_bytes(first) | 1
}

/// Whether a title texture has a staging buffer: a list recorded its
/// upload, and the lists that sample it check it at submission.
/// For the frame listing: whether a list has uploaded `resource`'s staging
/// buffer, and whether it was detiled since. None: it has none.
#[cfg(feature = "diagnostics")]
pub(crate) fn staged_state(resource: This) -> Option<(bool, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let staging = map.as_ref()?.get(&(resource as usize))?;
    Some((staging.uploaded.load(Relaxed), staging.dirty.load(Relaxed)))
}

/// The first level a title texture's staging buffer holds; `u32::MAX`
/// without one.
fn staged_from(resource: This) -> u32 {
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref()
        .and_then(|map| map.get(&(resource as usize)))
        .map_or(u32::MAX, |s| s.first)
}

/// Whether the levels from `first` on of `resource`'s host copy were filled
/// from the bytes title memory holds now: an upload would bring nothing new.
/// (Of 787 repeated uploads of a frame that streams 398 were equal in every
/// byte, and a texture uploaded again costs a staging buffer, a detiling and
/// a copy more than this look.) `VICTORY_TEXTURE_SAME=0`: not asked.
pub(crate) fn unchanged(resource: This, first: u32) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_SAME").is_none_or(|v| v != "0")) {
        return false;
    }
    let Some(copy) = crate::resource::made_copy(resource) else {
        return false;
    };
    let Some((from, held)) = *copy.holds.content.lock().unwrap_or_else(|e| e.into_inner()) else {
        return false;
    };
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else {
        return false;
    };
    let Some(layout) = crate::resource::texture_layout(&desc) else {
        return false;
    };
    let layout = &layout.planes[0].layout;
    if from > crate::resource::read_from(layout, first).max(copy.base) {
        return false;
    }
    let size = layout.bytes_from(from) as usize;
    with_read(size, |read| {
        if crate::host::read_there(memory, read) == 0 {
            return false;
        }
        digest(read) == held
    })
}

/// Where the levels from `first` on of a title texture are: address and
/// bytes.
pub(crate) fn title_span(resource: This, first: u32) -> Option<(u64, u64)> {
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let layout = crate::resource::texture_layout(&desc)?;
    let layout = &layout.planes[0].layout;
    Some((memory as u64, layout.bytes_from(crate::resource::read_from(layout, first))))
}

pub(crate) fn is_staged(resource: This) -> bool {
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().is_some_and(|map| map.contains_key(&(resource as usize)))
}

/// The bytes of a title texture's memory, and whether all of it is mapped,
/// if the texture has been staged for upload.
/// (Whether it is mapped is asked only if `ask`; else it counts as mapped.)
pub(crate) fn staged(resource: This, ask: bool) -> Option<(u64, bool)> {
    let s = {
        let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
        map.as_ref()?.get(&(resource as usize))?.clone()
    };
    Some((s.read as u64, !ask || committed(s.memory, s.read)))
}

/// Whether part of `[at, at + len)` is a view the runtime keeps in its books
/// alone (`VICTORY_SOFT_VIEWS`): memory to read through the copy, which takes
/// its bytes from the pages, not in place, which would make it a mapping of
/// the host's. Never without such views.
fn in_books(at: *const u8, len: usize) -> bool {
    crate::watch::soft().is_some() && !crate::watch::soft_runs(at as usize, len).is_empty()
}

/// Whether `[at, at + len)` is committed memory (streamed textures may be
/// unmapped until their pages arrive).
pub(crate) fn committed(at: *const u8, len: usize) -> bool {
    if crate::watch::soft().is_some() && len != 0 {
        // Views the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`)
        // are committed as far as the title goes, and stay as they are;
        // Windows is asked about what lies between them.
        let runs = crate::watch::soft_runs(at as usize, len);
        if !runs.is_empty() {
            let (mut from, end) = (at as usize, at as usize + len);
            for (run, bytes) in runs {
                if run > from && !committed_there(from as *const u8, run - from) {
                    return false;
                }
                from = run + bytes;
            }
            return from >= end || committed_there(from as *const u8, end - from);
        }
    }
    committed_there(at, len)
}

/// [`committed`], of memory that is no view in the runtime's books alone.
fn committed_there(at: *const u8, len: usize) -> bool {
    if by_query() {
        return committed_by_query(at, len);
    }
    if len == 0 {
        return true;
    }
    let (there, of) = readable(at as usize, len, true);
    there == of
}

/// Whether the two questions above and below are put to `VirtualQuery`, as
/// they were (`VICTORY_COMMITTED_QUERY=1`). `VirtualQuery` answers with the
/// length of the run of pages in the same state, which it finds by walking
/// the page tables to the run's end: 8.8 ms for one question in the title's
/// 1.1 GB block (round 6). The pass over the heap's views asks three or
/// more of them for every texture slot that is due, 3,000 slots a frame
/// when the card has no room (run 75): that pass then ran 208-264 ms, and
/// while it ran the submitting thread's write-watch askings waited behind
/// the walks (run 76: 8-22 askings a frame of 6-21 ms each, 46-172 ms).
fn by_query() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COMMITTED_QUERY").is_some_and(|v| v == "1"))
}

/// Of the kernel's pages that hold `[at, at + len)` (`len > 0`): how many
/// can be read, and how many there are; with `all`, it stops at the first
/// that cannot. One question to the kernel for up to 256 pages at once
/// (`QueryWorkingSetEx`: the state of each page asked about, no walk); a
/// page not in the working set may still be there (never touched, or
/// trimmed), and a one-byte read through the kernel says.
/// A page that is committed and may not be read counts as not there, which
/// is what the callers ask for: they read or write the memory next.
fn readable(at: usize, len: usize, all: bool) -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const KERNEL_PAGE: usize = 4096;
    let (first, last) = (at / KERNEL_PAGE, at.saturating_add(len - 1) / KERNEL_PAGE);
    let of = last - first + 1;
    let mut there = 0;
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut page = first;
    while page <= last {
        let n = (last - page + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            entry.VirtualAddress = ((page + i) * KERNEL_PAGE) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (i, entry) in info[..n].iter().enumerate() {
            // Bit 0 of the answer: the page is in the working set.
            // SAFETY: plain data the query filled in.
            let valid = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(((page + i) * KERNEL_PAGE) as *const u8, &mut byte) {
                there += 1;
            } else if all {
                return (there, of);
            }
        }
        page += n;
    }
    (there, of)
}

/// Whether [`mapped_bytes`] asks the kernel about the blocks of a texture
/// in batches, one question for up to 256 of them, where it asked one
/// question per block (`VICTORY_BATCHED_RESIDENCY=1`; off by default; also
/// by `VICTORY_AB`). The same page of each block is asked about and read
/// the same way when it is not in the working set ([`probe_pages`]), so the
/// answers are those of the walk ([`residency`]'s tests); a texture whose
/// first page is there costs one question less.
///
/// stellarr-studio/kelvaroq patch 0002 (`BATCHED_RESIDENCY`; GPL-3.0-or-
/// later): 256 blocks there took 104.3 us one by one, 6.57 us batched; a
/// tester's synthetic run, 512 blocks: 113.9 -> 9.0 us. The pass over the
/// heap's views asks this for every texture slot that is due. To measure:
/// `look_costs` below.
fn batched_residency() -> bool {
    crate::asked!("VICTORY_BATCHED_RESIDENCY")
}

/// For [`residency`]: whether each page at `asked` (at most
/// [`residency::MAX_BATCH`]) can be read, all asked in one question to the
/// kernel, as [`readable`] asks: in the working set, or else a one-byte
/// read through the kernel says.
fn probe_pages(asked: &[usize], there: &mut [bool]) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; residency::MAX_BATCH] = unsafe { std::mem::zeroed() };
    let n = asked.len().min(info.len());
    for (entry, &at) in info[..n].iter_mut().zip(asked) {
        entry.VirtualAddress = at as *mut _;
    }
    // SAFETY: `n` entries of the size given; our own process.
    let answered = unsafe {
        K32QueryWorkingSetEx(
            GetCurrentProcess(),
            info.as_mut_ptr().cast(),
            (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
        )
    } != 0;
    for ((out, entry), &at) in there.iter_mut().zip(&info[..n]).zip(asked) {
        // Bit 0 of the answer: the page is in the working set.
        // SAFETY: plain data the query filled in.
        let valid = answered && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
        *out = valid || crate::host::read_into(at as *const u8, &mut [0u8]);
    }
}

fn committed_by_query(at: *const u8, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut p = at as usize;
    let end = p + len;
    while p < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        if n == 0 || info.State != MEM_COMMIT {
            return false;
        }
        p = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

/// How many bytes of `[at, at + len)` are committed memory: all of a
/// texture that is there, some of one streaming in (its smaller mips lie
/// at the start of its memory, and their pages are mapped first), none of
/// one not there. With neither the first nor the last page committed the
/// answer is none without a look at the pages between (two queries for the
/// slots whose texture is away, which are asked again and again).
pub(crate) fn mapped_bytes(at: *const u8, len: usize) -> u64 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    if len == 0 {
        return 0;
    }
    let start = at as usize;
    let end = start.saturating_add(len);
    // Streamed textures lie in views of physical pages, of which the runtime
    // knows which are there: one look, where the host was asked for every
    // 64 KiB of the texture (and once more for each that is not there).
    // `VICTORY_MAPPED_BY_VIEWS=0`: the host is asked, as before.
    static BY_VIEWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *BY_VIEWS.get_or_init(|| std::env::var_os("VICTORY_MAPPED_BY_VIEWS").is_none_or(|v| v != "0"))
        && let Some(there) = crate::inplace::shown_bytes(start, len)
    {
        return there;
    }
    static BY_PAGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let by_page = || *BY_PAGE.get_or_init(|| std::env::var_os("VICTORY_MAPPED_BY_PAGE").is_some_and(|v| v == "1"));
    // By block, the blocks asked about in batches ([`batched_residency`]);
    // not with views in the runtime's books alone, which `committed` counts
    // as there for the two ends.
    if !by_query() && !by_page() && batched_residency() && crate::watch::soft().is_none() {
        return residency::mapped_bytes(start, len, probe_pages);
    }
    if !committed(at, 1) && !committed((end - 1) as *const u8, 1) {
        return 0;
    }
    if !by_query() {
        if by_page() {
            // By page, without the walk: whole pages, cut to the range.
            let (there, _) = readable(start, len, false);
            return (there as u64 * 4096).min(len as u64);
        }
        // By 64 KiB block, one page asked of each: the title's memory is
        // mapped in blocks of that size (the console's page), and the
        // answer is a measure of how much of a texture has arrived, not a
        // promise that every byte can be read (the upload reads through the
        // kernel). By page, a texture half there cost a failed kernel read
        // for each of its missing pages, every frame it stayed due: 1,663
        // textures "uploaded in part" kept the pass over the heap's views at
        // 90-160 ms a frame (run 81). `VICTORY_MAPPED_BY_PAGE=1`: by page.
        const BLOCK: usize = 64 << 10;
        let mut there = 0u64;
        let mut block = start & !(BLOCK - 1);
        while block < end {
            let (lo, hi) = (block.max(start), block.saturating_add(BLOCK).min(end));
            if readable(lo, 1, true).0 == 1 {
                there += (hi - lo) as u64;
            }
            block = block.saturating_add(BLOCK);
        }
        return there;
    }
    let (mut p, mut there) = (start, 0u64);
    while p < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if n == 0 || next <= p {
            break;
        }
        if info.State == MEM_COMMIT {
            there += (next - p) as u64;
        }
        p = next;
    }
    there
}

/// With `VICTORY_SHOW_MAPPED`: the first level the views of a texture start
/// at after an upload from level `first` that found level `mip` on mapped,
/// when the last upload said `previous`; `None`: as it is. An upload of the
/// less detailed levels alone (all of them there) cannot uncover a more
/// detailed one shown already; a partial one can still raise the level
/// (nightmarecatt/VIctory-NVIDIA 4a029b0b).
fn mapped_mip_next(previous: u32, mip: u32, first: u32) -> Option<u32> {
    if mip == first && first > previous {
        return None;
    }
    (mip != previous).then_some(mip)
}

/// The staging state of a title texture, made on first use.
fn staging(resource: This, copy: &crate::resource::HostTexture, first: u32) -> Option<Arc<Staging>> {
    let texture = &copy.texture;
    // Asked before the table is locked: the sweep lets go of a staging
    // buffer with its texture's host side locked, in that order.
    let on_demand = crate::resource::host_tiled(resource).is_some();
    // One made with `VICTORY_CARD_DETILE` the other way is made again (by
    // `VICTORY_AB`); levels on demand are detiled on the PC either way.
    let card_asked = card::on();
    let fits = |s: &Arc<Staging>| {
        s.first <= first.max(copy.base) && s.serial == copy.serial && (s.card_asked == card_asked || on_demand)
    };
    // The table is looked at, and let go while the staging is made (its
    // upload memory may take long to come: one thread making it held every
    // other that wanted staging, cxchhh, run tz3),
    // then taken again to note it; one another thread noted meanwhile is
    // taken instead.
    {
        let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = map.get_or_insert_with(HashMap::new).get(&(resource as usize)).filter(|s| fits(s)) {
            return Some(s.clone());
        }
    }
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let Some(layout) = crate::resource::texture_layout(&desc).map(|t| t.planes[0].layout.clone())
    else {
        once!(
            ?desc,
            "texture contents without a console layout not uploaded"
        );
        return None;
    };
    if layout.desc.swizzle.xor() {
        once!(?desc, "texture contents in an XOR mode not uploaded");
        return None;
    }
    let host = host()?;
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    // LOCAL (fxceless #489, "Fix stale frames in the opening video"): the
    // software-decoded movie's planes are linear single-level R8 textures
    // the decoder can write through another view of the same pages, which
    // the guard on the sampled view does not see: with a hash every eighth
    // frame the movie replayed its ring of three old frames (A, B, C, A, B,
    // C). Those are hashed at every check. `VICTORY_VIDEO_PLANES=0`: as before.
    static PLANES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let guard_view = !(*PLANES.get_or_init(|| std::env::var_os("VICTORY_VIDEO_PLANES").is_none_or(|v| v != "0"))
        && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM
        && d.MipLevels == 1
        && d.DepthOrArraySize == 1
        && layout.desc.swizzle == victory_formats::texture::Swizzle::LINEAR);
    // Which one-level R8 textures count as video planes, to check the rule
    // against the title's (the first few only).
    if d.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM && d.MipLevels == 1 {
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
            tracing::info!(
                width = d.Width,
                height = d.Height,
                layers = d.DepthOrArraySize,
                swizzle = ?layout.desc.swizzle,
                video_plane = !guard_view,
                "a one-level R8 texture staged"
            );
        }
    }
    let level0 = copy.base;
    let mips = level0 + u32::from(d.MipLevels);
    let first = crate::resource::read_from(&layout, first).max(level0).min(mips - 1);
    let read = layout.bytes_from(first) as usize;
    let count = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        mips - first
    } else {
        (mips - first) * u32::from(d.DepthOrArraySize)
    };
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut rows = vec![0u32; count as usize];
    let mut total = 0;
    // SAFETY: outputs for `count` subresources.
    unsafe {
        host.device.GetCopyableFootprints(
            &d,
            first - level0,
            count,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        );
    }
    let mips_staged = mips - first;
    let card = if card_asked {
        card::plan(&layout, read, on_demand, &footprints, &rows, |i| (first + i as u32 % mips_staged, i as u32 / mips_staged), total)
    } else {
        None
    };
    // The card's way: the staging buffer holds the tiled bytes only.
    let staged = card.as_ref().map_or(total, |card| card.raw);
    let room = StagingMemory::new(staged, wb_staging())?;
    tracing::debug!(?desc, total, "texture contents uploaded from title memory");
    // Views that follow the levels mapped (`VICTORY_SHOW_MAPPED`): of a
    // placed 2D texture of one layer and several levels the title fills.
    let follow_mapped_mips = crate::resource::show_mapped()
        && !on_demand
        && crate::resource::placed_filled(resource)
        && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.SampleDesc.Count == 1
        && layout.slices == 1
        && mips > 1;
    let s = Arc::new(Staging {
        room: Mutex::new(Some(Arc::new(room))),
        #[cfg(feature = "diagnostics")]
        size: staged,
        detiled_at: std::sync::atomic::AtomicU64::new(crate::host::moment()),
        footprints,
        rows,
        layout,
        mips,
        first,
        level0,
        read,
        serial: copy.serial,
        holds: copy.holds.clone(),
        follow_mapped_mips,
        mapped_mip: std::sync::atomic::AtomicU32::new(u32::MAX),
        once: std::sync::atomic::AtomicBool::new(once() && !on_demand && PICKING.get().is_some()),
        bytes: staged,
        memory,
        guard_view,
        last: Mutex::default(),
        dirty: std::sync::atomic::AtomicBool::new(true),
        uploaded: std::sync::atomic::AtomicBool::new(false),
        used: std::sync::atomic::AtomicU64::new(crate::host::moment()),
        fills: std::sync::atomic::AtomicU64::new(0),
        expected: std::sync::atomic::AtomicU64::new(0),
        on_demand,
        detiled: std::sync::atomic::AtomicU32::new(0),
        judged: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
        waiting: std::sync::atomic::AtomicU64::new(0),
        card,
        card_asked,
    });
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    if let Some(other) = map.get(&(resource as usize)).filter(|o| fits(o)) {
        return Some(other.clone());
    }
    map.insert(resource as usize, s.clone());
    // (Under the table's lock, as `forget` takes it out: a release meanwhile
    // leaves none behind.)
    live::add(resource as usize, memory as u64);
    Some(s)
}

#[cfg(test)]
mod partial_tests {
    /// A partly mapped texture read with the bytes its pages held before
    /// its texels landed is read again the frame after the guards see the
    /// write, not 30 frames later; with no write, every 30th frame.
    #[test]
    fn a_partly_mapped_texture_is_read_again_after_a_write() {
        use super::partial_due;
        assert!(partial_due(None, 100, false));
        assert!(partial_due(None, 100, true));
        assert!(!partial_due(Some(100), 100, true));
        assert!(partial_due(Some(100), 101, true));
        assert!(!partial_due(Some(100), 101, false));
        assert!(!partial_due(Some(100), 129, false));
        assert!(partial_due(Some(100), 130, false));
    }

    /// A texture that starts hot is hot from its first check for
    /// `HOT_FRAMES` frames, as before; with `VICTORY_TEXTURE_START_HOT=0`
    /// it is not hot then or after, but is met (not 0) unless met in frame 0.
    #[test]
    fn a_new_texture_starts_hot_unless_switched_off() {
        use super::{HOT_FRAMES, first_hot_until};
        let hot = |until: u64, frame: u64| frame < until;
        let until = first_hot_until(100, true);
        assert_eq!(until, 100 + HOT_FRAMES);
        assert!(hot(until, 100));
        assert!(hot(until, 100 + HOT_FRAMES - 1));
        assert!(!hot(until, 100 + HOT_FRAMES));
        let until = first_hot_until(100, false);
        assert_ne!(until, 0);
        assert!(!hot(until, 100));
        assert!(!hot(until, 101));
        assert_eq!(first_hot_until(0, false), 0);
        assert!(!hot(first_hot_until(0, false), 0));
    }

    use super::{page_reads, reach, touches};
    use victory_formats::texture::{Desc, Dimension, Layout, Part, Swizzle};

    /// A refresh of a write-watched texture with `VICTORY_TEXTURE_PARTIAL`,
    /// as `Staging::refresh_watched` makes it: only [`page_reads`] read into
    /// a buffer holding another texture's bytes, then only the blocks
    /// [`touches`] calls written detiled over the last detiling. It gives
    /// the rows a whole read and detiling gives, byte for byte, for a
    /// texture off the page grid, in each kind of layout.
    #[test]
    fn a_partial_refresh_is_a_whole_one() {
        const PAGE: usize = crate::watch::PAGE;
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let desc = |w, h, mips, bytes, swizzle| Desc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth: 1,
            mips,
            element_bytes: bytes,
            block: 1,
            samples: 1,
            swizzle,
        };
        let cases = [
            desc(1024, 1024, 11, 4, Swizzle::SW_64KB_S),
            Desc { block: 4, ..desc(2048, 1024, 12, 16, Swizzle::SW_64KB_D) },
            desc(700, 300, 10, 2, Swizzle::SW_4KB_S),
            desc(512, 512, 1, 1, Swizzle::LINEAR),
            Desc { depth: 3, ..desc(300, 200, 8, 8, Swizzle::SW_256B_D) },
        ];
        for d in cases {
            let l = Layout::new(&d).unwrap();
            let size = l.size as usize;
            for start in [0x10_0000usize, 0x10_3000, 0x10_0700] {
                let old: Vec<u8> = (0..size).map(|_| noise() as u8).collect();
                let mut new = old.clone();
                let (first, last) = (start / PAGE, (start + size).div_ceil(PAGE));
                let pages: Vec<usize> = (first..last).filter(|_| noise() % 4 == 0).collect();
                for &page in &pages {
                    let (lo, hi) = ((page * PAGE).max(start) - start, ((page + 1) * PAGE).min(start + size) - start);
                    if lo < hi {
                        new[lo + noise() as usize % (hi - lo)] ^= 0xa5;
                    }
                }
                let mut read = vec![0x77u8; size];
                for (from, to) in page_reads(&pages, start, size, reach(&l)) {
                    read[from..to].copy_from_slice(&new[from..to]);
                }
                let n = d.element_bytes as usize;
                for slice in 0..d.depth {
                    for (mip, m) in l.mips.iter().enumerate() {
                        let mip = mip as u32;
                        let pitch = (m.width as usize * n).next_multiple_of(256);
                        let len = pitch * m.height as usize;
                        let whole = |tiled: &[u8]| {
                            let mut out = vec![0u8; len];
                            l.detile(tiled, mip, slice, &mut out, pitch, len).unwrap();
                            out
                        };
                        let mut rows = whole(&old);
                        let written = |from: u64, to: u64| touches(&pages, start + from as usize, start + to as usize);
                        l.detile_part(&read, mip, slice, &mut rows, pitch, len, Part { rows: None, written: Some(&written) }).unwrap();
                        assert!(rows == whole(&new), "{d:?} at {start:#x} mip {mip} slice {slice}");
                    }
                }
            }
        }
    }

    #[test]
    fn pages_touch_what_they_hold() {
        const PAGE: usize = crate::watch::PAGE;
        let pages = [3, 4, 9];
        assert!(!touches(&pages, 0, 3 * PAGE));
        assert!(touches(&pages, 0, 3 * PAGE + 1));
        assert!(touches(&pages, 5 * PAGE - 1, 5 * PAGE));
        assert!(!touches(&pages, 5 * PAGE, 9 * PAGE));
        assert!(touches(&pages, 10 * PAGE - 1, 11 * PAGE));
        assert!(!touches(&pages, 10 * PAGE, 11 * PAGE));
        assert!(!touches(&[], 0, usize::MAX));
        // Reads: each page and the reach around it, cut to the texture,
        // overlaps taken once.
        let reads = page_reads(&pages, 2 * PAGE + 100, 8 * PAGE, 0x1000);
        let (p, r) = (PAGE, 0x1000);
        assert_eq!(reads, [(p - 100 - r, 2 * p - 100 + r), (2 * p - 100 + r, 3 * p - 100 + r), (7 * p - 100 - r, 8 * p)]);
    }
}

#[cfg(test)]
mod mapped_mip_tests {
    use super::mapped_mip_next;

    /// `VICTORY_SHOW_MAPPED` (nightmarecatt/VIctory-NVIDIA 4a029b0b): the
    /// level views start at moves with what each upload found mapped.
    #[test]
    fn views_follow_the_levels_an_upload_found_mapped() {
        // All mapped from the start: views as the title's (nothing to say).
        assert_eq!(mapped_mip_next(0, 0, 0), None);
        // Levels 0 to 4 unmapped: from 5 on.
        assert_eq!(mapped_mip_next(0, 5, 0), Some(5));
        // More arrives: from 3, then all of it.
        assert_eq!(mapped_mip_next(5, 3, 0), Some(3));
        assert_eq!(mapped_mip_next(3, 0, 0), Some(0));
        // An upload of levels 2 on alone, all there, uncovers nothing below.
        assert_eq!(mapped_mip_next(0, 2, 2), None);
        // But one of them in part raises the level.
        assert_eq!(mapped_mip_next(0, 4, 2), Some(4));
        assert_eq!(mapped_mip_next(4, 4, 2), None, "the same again");
    }
}

#[cfg(test)]
mod title_memory_tests {
    use super::with_title;

    /// The blocks asked about in batches ([`super::batched_residency`]) give
    /// the answers the walk block by block gave, on memory of the host's
    /// own: holes of whole blocks, a block with its first page away, ranges
    /// off the block and page grid, one past a batch.
    #[test]
    fn batched_blocks_answer_as_the_walk() {
        use windows_sys::Win32::System::Memory::*;
        const BLOCK: usize = super::residency::BLOCK;
        let blocks = super::residency::MAX_BATCH + 7;
        // The old walk ([`super::mapped_bytes`] with the switch off).
        let walk = |start: usize, len: usize| -> u64 {
            let end = start + len;
            if super::readable(start, 1, true).0 == 0 && super::readable(end - 1, 1, true).0 == 0 {
                return 0;
            }
            let mut there = 0;
            let mut block = start & !(BLOCK - 1);
            while block < end {
                let (lo, hi) = (block.max(start), (block + BLOCK).min(end));
                if super::readable(lo, 1, true).0 == 1 {
                    there += (hi - lo) as u64;
                }
                block += BLOCK;
            }
            there
        };
        // SAFETY: a reservation of our own; only committed pages are
        // written, and it is released at the end.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), blocks * BLOCK, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            for i in (0..blocks).filter(|i| i % 4 != 2) {
                let at = base.add(i * BLOCK);
                assert_eq!(VirtualAlloc(at.cast(), BLOCK, MEM_COMMIT, PAGE_READWRITE), at.cast());
                // Touched or not: in the working set, or read to tell.
                if i % 3 == 0 {
                    at.write_volatile(1);
                }
            }
            assert_ne!(VirtualFree(base.add(BLOCK).cast(), 4096, MEM_DECOMMIT), 0);
            let at = base as usize;
            for (start, len) in [
                (at + 12_345, (blocks - 3) * BLOCK + 89),
                (at, blocks * BLOCK),
                (at + 2 * BLOCK + 7, 11),
                (at + BLOCK + 75, 2 * BLOCK),
                (at + 3 * BLOCK - 1, 2),
            ] {
                assert_eq!(super::residency::mapped_bytes(start, len, super::probe_pages), walk(start, len), "{:#x} {len}", start - at);
            }
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
    }

    /// Title memory whose tail is reserved and not committed reads through
    /// the copy as its bytes and then zeros, without a fault; so does
    /// memory a page of which is taken away between two reads, and the
    /// zeros are zeros whatever the read buffer held before.
    #[test]
    fn an_uncommitted_tail_reads_as_zeros() {
        use windows_sys::Win32::System::Memory::*;
        const HEAD: usize = 0xb_0000;
        const SIZE: usize = 0x20_0000;
        // SAFETY: a private reservation of our own; only committed pages
        // are written in place, and nothing else reads them in place.
        unsafe {
            // The read buffer holds something else first.
            let other = vec![0x77u8; SIZE];
            with_title(other.as_ptr(), SIZE, |bytes| assert!(bytes.iter().all(|&b| b == 0x77)));
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            assert_eq!(VirtualAlloc(base.cast(), HEAD, MEM_COMMIT, PAGE_READWRITE), base.cast());
            base.write_bytes(0x5a, HEAD);
            with_title(base, SIZE, |bytes| {
                assert!(bytes[..HEAD].iter().all(|&b| b == 0x5a), "what is mapped");
                assert!(bytes[HEAD..].iter().all(|&b| b == 0), "what is not: zeros");
            });
            // The title takes a page in the middle away: zeros from then
            // on, the rest as before.
            assert_ne!(VirtualFree(base.add(0x4_0000).cast(), 0x1_0000, MEM_DECOMMIT), 0);
            with_title(base, SIZE, |bytes| {
                assert!(bytes[..0x4_0000].iter().all(|&b| b == 0x5a));
                assert!(bytes[0x4_0000..0x5_0000].iter().all(|&b| b == 0));
                assert!(bytes[0x5_0000..HEAD].iter().all(|&b| b == 0x5a));
                assert!(bytes[HEAD..].iter().all(|&b| b == 0));
            });
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
    }

    /// The texture both device-loss runs named last (16 texels wide, 4 or 8
    /// high, format 10, layout 0x100, console flags 0x300000; its memory
    /// began 0x300 into a page in run 73 and 0x700 in run 72, and here also
    /// 0xf00, so that a page line runs through it): what the detiling is
    /// given and what it writes are the same read in place and read through
    /// the copy, and the rows it writes end where the staging buffer the
    /// host sizes for it ends (896 bytes for 4 rows of 128 bytes 256 apart,
    /// 1,920 for 8).
    #[test]
    fn the_small_texture_of_runs_72_and_73_detiles_the_same_both_ways() {
        use windows_sys::Win32::System::Memory::*;
        for (height, within) in [(4u32, 0x300usize), (8, 0x700), (4, 0xf00), (8, 0xf00)] {
            // The description as the log printed it, word for word.
            let words: [u32; 14] = [3, 0, 0, 0, 16, 0, height, 65537, 10, 1, 0, 256, 3_145_728, 0];
            // SAFETY: fourteen words are a resource description (56 bytes,
            // plain numbers).
            let desc: crate::resource::ResourceDesc = unsafe { std::mem::transmute(words) };
            let layout = crate::resource::texture_layout(&desc)
                .expect("a console layout")
                .planes[0]
                .layout
                .clone();
            let size = layout.size as usize;
            let (row, pitch) = (16 * 8, 256usize);
            assert!(size >= row * height as usize, "the layout holds every texel");
            // Committed pages and a reserved one after them; the texture
            // begins `within` bytes into the first, as the title placed it.
            // SAFETY: our own reservation; the committed part is written
            // and read in place, by this thread alone.
            unsafe {
                let pages = size.div_ceil(4096) + 1;
                let base = VirtualAlloc(std::ptr::null(), (pages + 1) * 4096, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
                assert!(!base.is_null());
                assert_eq!(VirtualAlloc(base.cast(), pages * 4096, MEM_COMMIT, PAGE_READWRITE), base.cast());
                for i in 0..pages * 4096 {
                    base.add(i).write((i * 7 + i / 251) as u8);
                }
                let memory = base.add(within);
                let in_place = std::slice::from_raw_parts(memory, size);
                // The bytes: the same in place and through the copy.
                with_title(memory, size, |copied| assert_eq!(copied, in_place));
                // What the detiling writes: the same, and inside the bytes
                // the host's staging buffer for this texture has.
                let staged = (height as usize - 1) * pitch + row;
                assert_eq!(staged, if height == 4 { 896 } else { 1920 });
                let detile = |tiled: &[u8]| {
                    // The slice `Staging::detile` hands over: whole rows.
                    let mut linear = vec![0xeeu8; pitch * height as usize];
                    layout
                        .detile(tiled, 0, 0, &mut linear, pitch, pitch * height as usize)
                        .expect("detiled");
                    linear
                };
                let direct = detile(in_place);
                let through = with_title(memory, size, |copied| detile(copied));
                assert_eq!(direct, through);
                for y in 0..height as usize {
                    assert!(direct[y * pitch..][..row].iter().any(|&b| b != 0xee), "row {y} written");
                    assert!(direct[y * pitch + row..(y + 1) * pitch].iter().all(|&b| b == 0xee), "nothing past row {y}");
                }
                // A buffer of exactly the staged bytes is enough.
                let mut exact = vec![0u8; staged];
                layout
                    .detile(in_place, 0, 0, &mut exact, pitch, pitch * height as usize)
                    .expect("the staging buffer's bytes are enough");
                assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
            }
        }
    }
}

/// How long this PC's card takes to make the allocations a staged texture needs, for
/// `cargo test -p victory-gpu allocation_costs -- --ignored --nocapture`.
#[cfg(test)]
mod allocation_costs {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn texture(size: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size),
            Height: size,
            DepthOrArraySize: 1,
            MipLevels: 0,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    fn buffer(size: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    fn committed(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, flags: D3D12_HEAP_FLAGS, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
        let mut out = None;
        // SAFETY: plain creation.
        unsafe { device.CreateCommittedResource(&heap, flags, desc, state, None, &mut out) }.expect("committed");
        out.unwrap()
    }

    fn timed(what: &str, n: usize, threads: usize, make: &(dyn Fn(usize) -> ID3D12Resource + Sync)) {
        let began = std::time::Instant::now();
        let all: Vec<_> = std::thread::scope(|s| {
            (0..threads)
                .map(|t| s.spawn(move || (t..n).step_by(threads).map(make).collect::<Vec<_>>()))
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });
        let took = began.elapsed().as_secs_f64() * 1e3;
        println!("{what}, {threads} thread(s): {n} in {took:.1} ms, {:.0} us each", took * 1e3 / n as f64);
        drop(all);
    }

    /// What a look at how much of a texture is there costs: by questions to
    /// the host, and by the runtime's record of its views.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn look_costs() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const BLOCK: usize = 64 << 10;
        for (name, blocks, there) in [("350 KB, all there", 6, 6), ("22 MB, all there", 350, 350), ("22 MB, 1 MB there", 350, 16)] {
            let make = || {
                // SAFETY: a reservation of our own, of which the first part
                // is committed and touched.
                unsafe {
                    let at = VirtualAlloc(std::ptr::null(), blocks * BLOCK, MEM_RESERVE, PAGE_READWRITE);
                    VirtualAlloc(at, there * BLOCK, MEM_COMMIT, PAGE_READWRITE);
                    std::ptr::write_bytes(at.cast::<u8>(), 1, there * BLOCK);
                    at as usize
                }
            };
            let (asked, noted) = (make(), make());
            for block in 0..there {
                crate::title_memory_view(noted + block * BLOCK, BLOCK, 9, 0);
            }
            for (how, at) in [("asking the host", asked), ("by the views", noted)] {
                const N: u32 = 200;
                let began = std::time::Instant::now();
                for _ in 0..N {
                    assert_eq!(super::mapped_bytes(at as *const u8, blocks * BLOCK), (there * BLOCK) as u64);
                }
                println!("{name}, {how}: {:.1} us a look", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
            }
            // The blocks asked about in batches (`VICTORY_BATCHED_RESIDENCY`).
            const N: u32 = 200;
            let began = std::time::Instant::now();
            for _ in 0..N {
                assert_eq!(super::residency::mapped_bytes(asked, blocks * BLOCK, super::probe_pages), (there * BLOCK) as u64);
            }
            println!("{name}, asking the host in batches: {:.1} us a look", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
            crate::inplace::views_gone(noted, blocks * BLOCK);
        }
    }

    /// The digest tells every length and every changed byte apart, zeros
    /// among them; so does the XXH3-style one (`VICTORY_TEXTURE_XXH`).
    #[test]
    fn a_digest_tells_bytes_apart() {
        tells_apart(&super::digest);
        tells_apart(&super::digest_folded);
        tells_apart(&|bytes| super::Digest(super::quick::digest_wide(bytes)));
        tells_apart(&|bytes| super::Digest(super::quick::digest_wide_with(bytes, 0)));
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("aes") {
            // SAFETY: the processor has AES-NI.
            tells_apart(&|bytes| unsafe { super::digest_aes(bytes) });
        }
    }

    /// The digests of `base` with each one bit of `bits` turned over, and
    /// each two of them: how many of them are another's.
    #[cfg(target_arch = "x86_64")]
    fn collisions_among_flips(digest: &dyn Fn(&[u8]) -> super::Digest, base: &[u8], bits: &[usize]) -> usize {
        let mut all = vec![digest(base).0];
        for (k, &a) in bits.iter().enumerate() {
            let mut once = base.to_vec();
            once[a / 8] ^= 1 << (a % 8);
            all.push(digest(&once).0);
            for &c in &bits[k + 1..] {
                let mut twice = once.clone();
                twice[c / 8] ^= 1 << (c % 8);
                all.push(digest(&twice).0);
            }
        }
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        n - all.len()
    }

    /// [`super::digest_aes`] with its lanes met by one round each, as it was
    /// first written in the source: the negative control of
    /// `no_two_changes_cancel_in_the_aes_digest`.
    ///
    /// # Safety
    /// The processor has AES-NI and SSE2.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "aes,sse2")]
    unsafe fn aes_digest_met_by_one_round(bytes: &[u8]) -> super::Digest {
        use std::arch::x86_64::{__m128i, _mm_aesenc_si128, _mm_loadu_si128, _mm_set_epi64x, _mm_storeu_si128};
        // SAFETY: as in `digest_aes`.
        unsafe {
            let key = |i: u64| {
                _mm_set_epi64x(
                    (i.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x9e37) as i64,
                    !i.wrapping_mul(0x9e37_79b9_7f4a_7c15) as i64,
                )
            };
            let mut lane: [__m128i; 8] = std::array::from_fn(|i| key(i as u64 + 1));
            let mut absorb = |block: &[u8; 128]| {
                let at = block.as_ptr().cast::<__m128i>();
                for (i, one) in lane.iter_mut().enumerate() {
                    *one = _mm_aesenc_si128(*one, _mm_loadu_si128(at.add(i)));
                }
            };
            let mut blocks = bytes.chunks_exact(128);
            for block in &mut blocks {
                absorb(block.try_into().unwrap_or(&[0; 128]));
            }
            let rest = blocks.remainder();
            let mut last = [0u8; 128];
            last[..rest.len()].copy_from_slice(rest);
            absorb(&last);
            let len = _mm_set_epi64x(bytes.len() as i64, !(bytes.len() as i64));
            let a = _mm_aesenc_si128(_mm_aesenc_si128(lane[0], lane[1]), key(20));
            let b = _mm_aesenc_si128(_mm_aesenc_si128(lane[2], lane[3]), len);
            let c = _mm_aesenc_si128(_mm_aesenc_si128(lane[4], lane[5]), key(21));
            let d = _mm_aesenc_si128(_mm_aesenc_si128(lane[6], lane[7]), key(22));
            let e = _mm_aesenc_si128(_mm_aesenc_si128(a, b), key(23));
            let f = _mm_aesenc_si128(_mm_aesenc_si128(c, d), key(24));
            let met = _mm_aesenc_si128(_mm_aesenc_si128(e, f), key(25));
            let mut out = [0u8; 16];
            _mm_storeu_si128(out.as_mut_ptr().cast(), met);
            super::Digest(u128::from_le_bytes(out))
        }
    }

    /// Pairs of one-bit changes, in 520 bytes of noise and of zeros (four
    /// 128-byte blocks and a tail, the places a lane's change meets
    /// another's) and in 4 KiB of both spread over its blocks: no two have
    /// the same digest of AES rounds (`VICTORY_DIGEST_AES`), as with the
    /// folded one; the version whose lanes meet by one round has some (83 in
    /// the source's run of this test). From another fork.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn no_two_changes_cancel_in_the_aes_digest() {
        if !std::arch::is_x86_feature_detected!("aes") {
            return;
        }
        let mut state = 0x1234_5678_9ABC_DEF1_u64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state as u8
                })
                .collect()
        };
        // Every seventh bit of 520 bytes and the 64 of the last eight.
        let mut near: Vec<usize> = (0..520 * 8).filter(|b| b % 7 == 0).chain(4096..4160).collect();
        near.sort_unstable();
        near.dedup();
        // A bit in each of eleven places of each of 32 blocks, and the end of 4 KiB.
        let mut spread: Vec<usize> = Vec::new();
        for block in 0..32 {
            for place in [0usize, 3, 4, 15, 16, 20, 31, 64, 67, 112, 127] {
                spread.push((block * 128 + place) * 8 + (block + place) % 8);
            }
        }
        spread.extend((4096 - 70..4096).map(|b| b * 8 + 1));
        spread.sort_unstable();
        spread.dedup();
        let real = |bytes: &[u8]| {
            // SAFETY: the processor has AES-NI.
            unsafe { super::digest_aes(bytes) }
        };
        let control = |bytes: &[u8]| {
            // SAFETY: the processor has AES-NI.
            unsafe { aes_digest_met_by_one_round(bytes) }
        };
        let (mut thin, mut thick) = (0, 0);
        for (base, bits) in [(noise(520), &near), (vec![0; 520], &near), (noise(4096), &spread), (vec![0; 4096], &spread)] {
            assert_eq!(collisions_among_flips(&real, &base, bits), 0, "{} bytes", base.len());
            thin += collisions_among_flips(&control, &base, bits);
            if base.len() == 520 {
                thick += collisions_among_flips(&super::digest_folded, &base, bits);
            }
        }
        println!("pairs of changes with one digest: folded {thick}, met by one round {thin}, real 0");
        assert_eq!(thick, 0, "the folded digest");
        assert!(thin > 20, "the control has {thin} of them: the test could not tell it from the real one");
    }

    /// A change of one bit turns over half the 128 bits of the digest of AES
    /// rounds, on average, in a megabyte as in a short run, whichever lane it
    /// is in. From another fork.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_changed_bit_turns_half_the_aes_digest_over() {
        if !std::arch::is_x86_feature_detected!("aes") {
            return;
        }
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let real = |bytes: &[u8]| {
            // SAFETY: the processor has AES-NI.
            unsafe { super::digest_aes(bytes) }
        };
        for len in [1usize, 15, 16, 127, 128, 129, 1000, 1 << 20] {
            let bytes: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let was = real(&bytes).0;
            let flips = 300.min(len * 8);
            let mut turned = 0u32;
            let mut least = u32::MAX;
            for _ in 0..flips {
                let bit = (next() as usize) % (len * 8);
                let mut once = bytes.clone();
                once[bit / 8] ^= 1 << (bit % 8);
                let now = (real(&once).0 ^ was).count_ones();
                turned += now;
                least = least.min(now);
            }
            let mean = f64::from(turned) / flips as f64;
            assert!((60.0..68.0).contains(&mean), "{len} bytes: {mean}");
            assert!(least > 30, "{len} bytes: a flip turned over {least} bits");
        }
    }

    fn tells_apart(digest: &dyn Fn(&[u8]) -> super::Digest) {
        let zeros = [0u8; 400];
        let mut seen: Vec<super::Digest> = (0..400).map(|n| digest(&zeros[..n])).collect();
        for at in 0..400 {
            for value in [1u8, 0x80, 0xff] {
                let mut bytes = zeros;
                bytes[at] = value;
                seen.push(digest(&bytes));
            }
        }
        let text: Vec<u8> = (0..400u32).map(|i| ((i * 37) >> 2) as u8).collect();
        for at in 0..399 {
            let mut bytes = text.clone();
            bytes.swap(at, at + 1);
            if bytes != text {
                seen.push(digest(&bytes));
            }
        }
        // Long ones: a bit flipped at every 13th byte, and lengths.
        let long: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for at in (0..5000).step_by(13) {
            let mut bytes = long.clone();
            bytes[at] ^= 1 << (at % 8);
            seen.push(digest(&bytes));
        }
        for n in 4000..5000 {
            seen.push(digest(&long[..n]));
        }
        seen.push(digest(&text));
        let n = seen.len();
        seen.sort_unstable_by_key(|d| d.0);
        seen.dedup();
        assert_eq!(seen.len(), n);
        assert_eq!(digest(&text), digest(&text.clone()));
    }

    /// What a texture met for the first time costs, by step, in
    /// milliseconds a megabyte on one thread: for whether a store of
    /// detiled copies on disk could be worth it (its key is a hash of the
    /// title's bytes, so reading and hashing them stay; `VICTORY_BENCH_FILE`
    /// is a big file to read past the system's cache).
    #[test]
    #[ignore = "a measurement, not a check"]
    fn cold_texture_costs() {
        let Some(host) = crate::host::host() else { return };
        let desc = [3u32, 0, 0, 0, 1024, 0, 1024, 0xb_0001, 98, 1, 0, 0x105, 0, 0];
        // SAFETY: 56 bytes in the description's layout.
        let desc = unsafe { desc.as_ptr().cast::<crate::resource::ResourceDesc>().read_unaligned() };
        let layout = crate::resource::texture_layout(&desc).unwrap().planes[0].layout.clone();
        let size = layout.size as usize;
        let title: Vec<u8> = (0..size).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let (_buffer, up) = host.upload_buffer(2 * layout.size).unwrap();
        // SAFETY: the mapping.
        let up = unsafe { std::slice::from_raw_parts_mut(up, 2 * size) };
        let mut read = vec![0u8; size];
        const N: u32 = 200;
        let per_mb = |t: std::time::Duration| t.as_secs_f64() * 1e3 / (f64::from(N) * size as f64 / 1e6);
        let timed = |what: &str, f: &mut dyn FnMut()| {
            f();
            let started = std::time::Instant::now();
            (0..N).for_each(|_| f());
            println!("{what}: {:.3} ms/MB", per_mb(started.elapsed()));
        };
        timed("read through the kernel or a safe copy", &mut || {
            std::hint::black_box(crate::host::read_into(title.as_ptr(), &mut read));
        });
        timed("blake3", &mut || {
            std::hint::black_box(blake3::hash(&title));
        });
        timed("digest", &mut || {
            std::hint::black_box(super::digest(&title));
        });
        timed("XXH3-style digest (VICTORY_TEXTURE_XXH)", &mut || {
            std::hint::black_box(super::quick::digest_wide(&title));
        });
        timed("detiled into upload memory", &mut || {
            let mut at = 0;
            for (mip, m) in layout.mips.iter().enumerate() {
                let pitch = (m.width as usize * 16).next_multiple_of(256);
                let len = pitch * m.height as usize;
                layout.detile(&title, mip as u32, 0, &mut up[at..at + len], pitch, len).unwrap();
                at += len.next_multiple_of(512);
            }
        });
        timed("copied into upload memory", &mut || up[..size].copy_from_slice(&title));
        // The same into write-back memory (VICTORY_TEXTURE_WB_STAGING).
        let (_shared, wb) = host.shared_buffer(2 * layout.size).unwrap();
        // SAFETY: the mapping.
        let wb = unsafe { std::slice::from_raw_parts_mut(wb, 2 * size) };
        timed("detiled into write-back memory", &mut || {
            let mut at = 0;
            for (mip, m) in layout.mips.iter().enumerate() {
                let pitch = (m.width as usize * 16).next_multiple_of(256);
                let len = pitch * m.height as usize;
                layout.detile(&title, mip as u32, 0, &mut wb[at..at + len], pitch, len).unwrap();
                at += len.next_multiple_of(512);
            }
        });
        timed("copied into write-back memory", &mut || wb[..size].copy_from_slice(&title));
        if let Some(file) = std::env::var_os("VICTORY_BENCH_FILE") {
            use std::os::windows::fs::{FileExt, OpenOptionsExt};
            const NO_BUFFERING: u32 = 0x2000_0000;
            let file = std::fs::OpenOptions::new().read(true).custom_flags(NO_BUFFERING).open(file).unwrap();
            let len = file.metadata().unwrap().len();
            let mut block = vec![0u8; size + 4096];
            let skew = block.as_ptr().align_offset(4096);
            let n = size / 4096 * 4096;
            let mut at = 0u64;
            timed("read from the disk, one request at a time", &mut || {
                at = (at + 7919 * 4096 * 64) % (len - n as u64) / 4096 * 4096;
                file.seek_read(&mut block[skew..skew + n], at).unwrap();
            });
        }
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn allocation_costs() {
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        let not_zeroed = D3D12_HEAP_FLAG_CREATE_NOT_ZEROED;
        const N: usize = 1000;
        for size in [128u32, 512, 1024] {
            let (t, b) = (texture(size), buffer(u64::from(size * size) * 4 / 3 + 65536));
            println!("-- BC7 {size}x{size}");
            for threads in [1, 4, 8] {
                timed("texture committed", N, threads, &|_| committed(device, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_FLAG_NONE, &t));
                timed("texture committed not zeroed", N, threads, &|_| committed(device, D3D12_HEAP_TYPE_DEFAULT, not_zeroed, &t));
                let mapped = |flags| {
                    let b = &b;
                    move |_| {
                        let r = committed(device, D3D12_HEAP_TYPE_UPLOAD, flags, b);
                        let mut data = std::ptr::null_mut();
                        // SAFETY: a live upload buffer.
                        unsafe { r.Map(0, None, Some(&mut data)) }.unwrap();
                        // SAFETY: the first byte of the mapping (its first touch).
                        unsafe { data.cast::<u8>().write_volatile(1) };
                        r
                    }
                };
                timed("staging committed and mapped", N, threads, &mapped(D3D12_HEAP_FLAG_NONE));
                timed("staging committed and mapped, not zeroed", N, threads, &mapped(not_zeroed));
            }
            // SAFETY: plain query.
            let info = unsafe { device.GetResourceAllocationInfo(0, &[t]) };
            let per_heap = ((64u64 << 20) / info.SizeInBytes).max(1) as usize;
            let heaps: Vec<ID3D12Heap> = (0..N.div_ceil(per_heap))
                .map(|_| {
                    let desc = D3D12_HEAP_DESC {
                        SizeInBytes: per_heap as u64 * info.SizeInBytes,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | not_zeroed,
                        ..Default::default()
                    };
                    let mut heap = None;
                    // SAFETY: plain creation.
                    unsafe { device.CreateHeap(&desc, &mut heap) }.expect("heap");
                    heap.unwrap()
                })
                .collect();
            let place = |i: usize| {
                let mut out: Option<ID3D12Resource> = None;
                let at = (i % per_heap) as u64 * info.SizeInBytes;
                // SAFETY: a part of a live heap no other texture has.
                unsafe { device.CreatePlacedResource(&heaps[i / per_heap], at, &t, D3D12_RESOURCE_STATE_COMMON, None, &mut out) }.expect("placed");
                out.unwrap()
            };
            timed("texture placed in 64 MB heaps", N, 1, &place);
            timed("texture placed in 64 MB heaps", N, 8, &place);
        }
    }
}
