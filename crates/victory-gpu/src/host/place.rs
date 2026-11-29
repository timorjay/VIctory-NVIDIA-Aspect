//! The title's buffer copies, done on the card at their place in the list
//! (`VICTORY_COPIES_IN_PLACE`, on by default; `0`: all at submission, on the
//! CPU, as before).
//!
//! A buffer copy was done in title memory when its list was submitted, before
//! any draw of the submission ran, and the host copies refreshed after it.
//! That is another order than the list's: draws ahead of the copy read what
//! it put; of two copies to the same bytes with a draw behind each, both
//! draws read the second; a source that a dispatch of the same submission
//! writes first was read as it was before it; and a destination the
//! submissions in the air still read changed under them (where its host copy
//! has one side only, `crate::shadow::card_all`).
//!
//! Now the list copies, in the destination's host copy: out of the source's
//! host copy where shaders write that one, else out of upload memory of the
//! list that takes the source's bytes when the list is submitted (a source
//! shaders never wrote is the title's CPU's, or a copy's put there earlier in
//! the submission). What is written there is a shader's write from then on:
//! the bytes are declared, and what the card made of them is put into title
//! memory before the title is told of the submission.
//!
//! Title memory takes the copy at submission as well, as it did: fills of
//! upload memory, textures and host copies that lie over the same bytes read
//! it there. The reference of the destination's host copy takes the same
//! bytes ([`Shadow::placed_copy`]), so what the landing finds is what the card
//! made of them afterwards (a counter copied to zero and counted up; a source
//! that a shader wrote in between), and nothing is sent up over it. Where
//! flights in the air may write the source or the destination this is left to
//! the landing: what they wrote is not in title memory yet, and what they
//! will put there must not stand over this copy's bytes. If a step of the
//! submission reads the destination on the CPU, it waits for them instead
//! ([`Placed::waits`]).
//!
//! Copies to memory that has no host copy yet are done as before: nothing on
//! the card has read or written it. So are those of more than 8 MiB out of
//! memory shaders do not write (streaming).

use super::*;
use crate::shadow::Shadow;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPIES_IN_PLACE").is_none_or(|v| v != "0"))
}

/// The most bytes copied out of memory shaders do not write.
const MOST: usize = 8 << 20;

/// Since the last frame-rate line: copies at their place, their bytes, those
/// out of a host copy, and texture copies out of one.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Whether a constant buffer that reads only bytes a copy at its place wrote
/// earlier in the same list is read out of that copy's destination on the
/// card, at the draw's place ([`HostList::place_constant`];
/// `VICTORY_PLACED_SNAPSHOT=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs: what a recording records while it is
/// off is filled as before).
///
/// Before: such constants (a slot of a descriptor table, or a root constant
/// buffer that is not 256-byte aligned in its host copy) are a fill of the
/// list's upload memory at submission, out of title memory, which takes the
/// copy at submission too ([`Placed::prepare`]). So they read the copy as the
/// CPU made it there: its source as title memory held it at submission, not
/// as a dispatch ahead of it in the submission left it (the card's copy reads
/// that), and not what a dispatch between the copy and the draw wrote over
/// it. Where flights in the air may write the source or the destination,
/// title memory is not given the copy at submission at all, and the fill is
/// a step that reads the destination on the CPU: the submission waits for
/// those flights ([`Waits::ForReaders`]). With the steps done on the card
/// (`VICTORY_CARD_STEPS`) such a fill is taken to the card, in front of all
/// the lists, so ahead of the copy that stands before it in its list: the
/// plan refuses it, and a submission cannot be cut inside one list, so it
/// waits as well (`card_steps::placed_order`). The title's ring of constants
/// is written that way, one copy of a few hundred bytes a frame with the
/// draws behind it reading it (run n19: 40 to 60 ms stood until the flights
/// had landed).
///
/// Now: the list copies the bytes out of the destination's host copy, behind
/// a barrier for everything recorded before, into a buffer of its own, and
/// the constants are read there. That is what a root constant buffer that is
/// aligned in its host copy already reads (`draw::root_view` points it at the
/// host copy itself), and what D3D12's order says the draw sees. No step is
/// added: nothing is read on the CPU, so nothing waits for it, and the plan
/// of steps done on the card has no fill behind the copy to refuse. Taken
/// only where the last copy at its place in this recording that meets the
/// bytes wrote all of them, into one host copy; a buffer copy done on the CPU
/// over them, or a step of ours that may write anything, recorded since,
/// gives them back to the fill ([`Snapshots`]).
///
/// Beside the other switches: nothing is written on the CPU's side of a host
/// copy or in title memory (the copy's own `Shadow::placed_copy`, which waits
/// for the sends' copies, is as it was), so `VICTORY_SEND_FUSED`,
/// `VICTORY_SEND_DMA` and the send thread have nothing new to wait for: the
/// sends reach the card ahead of the lists, the copy after them, the read
/// after the copy. `VICTORY_CARD_MERGE`'s pass runs ahead of the lists too,
/// and keeps the copy's bytes off the card's side until the copy's place
/// (`merge::placed_writing`): the read is behind it. No step is done at
/// submission, so `VICTORY_ONE_JOIN` has nothing to join (the copy stays a
/// point where it joins). It is recorded into the title's list by the thread
/// that records it, as the copy is; `VICTORY_CARD_RECORD_SEND` records only
/// lists of ours on the send thread, and they stand ahead of the title's.
///
/// Ported from trustno1-coder/VIctory-NVIDIA af242dab (`place_constant`,
/// GPL-3.0), where it is on by default and turns `VICTORY_PLACED_ORDER` on
/// with it. It changes the bytes a draw reads where a dispatch wrote the
/// copy's source earlier in the submission, or its destination between the
/// copy and the draw (the card's bytes now, the CPU's before): to be checked
/// in the title (the opening and a crowded scene, captures against the switch
/// off, `VICTORY_REFRESH_CHECK=1`).
pub(super) fn snapshot() -> bool {
    crate::asked!("VICTORY_PLACED_SNAPSHOT")
}

/// Since the last frame line: constants read at a copy's place
/// ([`snapshot`]), and their bytes.
static SNAPSHOT_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The buffers constants are read into at a copy's place hold at least this
/// many bytes (one constant buffer of the most a view shows).
const SNAPSHOT_BUFFER: u64 = 64 << 10;

/// What a recording keeps for [`HostList::place_constant`]; emptied with the
/// list's other steps.
#[derive(Default)]
pub(super) struct Snapshots {
    /// What copies at their place wrote, in the list's order:
    /// `[dst, dst + len)` and the destination's host copy.
    written: Vec<(usize, usize, std::sync::Arc<Shadow>)>,
    /// The buffer constants are copied into: its bytes, the bytes used.
    buffer: Option<(ID3D12Resource, u64, u64)>,
}

impl Snapshots {
    /// Emptied as a new one is, its list keeping the room `room` says
    /// (`VICTORY_DEFERRED_ROOM`, [`super::room`]).
    pub(super) fn emptied(&mut self, room: &mut super::room::Emptier) {
        let Snapshots { written, buffer } = self;
        room.empty(written);
        *buffer = None;
    }

    /// A buffer copy done on the CPU at submission writes title memory
    /// `[at, at + len)`: a copy at its place is not the last to write it any
    /// more, and a fill reads it as before.
    pub(super) fn title_copy(&mut self, at: usize, len: usize) {
        if !self.written.is_empty() {
            forget_under(&mut self.written, at, at.saturating_add(len));
        }
    }

    /// A step of ours that may write any title memory was recorded.
    pub(super) fn title_run(&mut self) {
        self.written.clear();
    }
}

/// Of `written`, what meets `[from, to)` goes: all of it, however little
/// meets (a copy at its place is the last word on all of its bytes or on
/// none).
fn forget_under<T>(written: &mut Vec<(usize, usize, T)>, from: usize, to: usize) {
    written.retain(|&(a, b, _)| b <= from || to <= a);
}

/// Of `written` (ranges in the order they were written, each with what wrote
/// it): what wrote `[from, to)` last, if that wrote all of it. `None` if the
/// last one that meets it leaves some of it out, or none meets it.
fn last_cover<T>(written: &[(usize, usize, T)], from: usize, to: usize) -> Option<&T> {
    let (a, b, by) = written.iter().rev().find(|&&(a, b, _)| a < to && from < b)?;
    (*a <= from && to <= *b).then_some(by)
}

/// [`SNAPSHOT_STATS`] on a line of its own, at the frame line.
#[cfg(feature = "diagnostics")]
pub(super) fn snapshot_line(frames: f64) {
    let [n, bytes] = std::array::from_fn(|i| SNAPSHOT_STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if n == 0.0 {
        return;
    }
    tracing::info!(
        "constants read at a copy's place in its list per frame (VICTORY_PLACED_SNAPSHOT): {n:.1}, {:.1} KB",
        bytes / 1e3
    );
}

/// What the CPU does at submission for a copy at its place in a list.
pub(super) struct Placed {
    pub(super) dst: usize,
    pub(super) src: usize,
    pub(super) len: usize,
    /// The destination's host copy.
    pub(super) shadow: std::sync::Arc<Shadow>,
    /// Upload memory the list copies from, to be given the source's bytes.
    from: Option<usize>,
}

impl Placed {
    /// Whether the source is taken on the CPU at submission (into upload
    /// memory of the list), not read out of a host copy on the card.
    pub(super) fn source_on_cpu(&self) -> bool {
        self.from.is_some()
    }

    /// Whether flights that write `written` are waited for.
    pub(super) fn waits(&self, written: &[(usize, usize)]) -> Waits {
        let source = touches(written, self.src, self.src + self.len);
        if source && self.from.is_some() {
            return Waits::Yes;
        }
        match source || touches(written, self.dst, self.dst + self.len) {
            true => Waits::ForReaders,
            false => Waits::No,
        }
    }

    /// At submission, in the order of the steps: the list's upload memory
    /// takes the source's bytes and, if `free` (no flight in the air may write
    /// source or destination), title memory at the destination does. Gives
    /// the bytes if it took them.
    pub(super) fn prepare(&self, free: bool) -> Option<Vec<u8>> {
        if !free && self.from.is_none() {
            return None;
        }
        let mut bytes = vec![0u8; self.len];
        // (What is not there reads as zeros, as any copy's source.)
        copy_mapped(bytes.as_mut_ptr(), self.src as *const u8, self.len, false);
        if let Some(to) = self.from {
            // SAFETY: the list's own upload memory of that many bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, self.len) };
        }
        if !free {
            return None;
        }
        copy_mapped(self.dst as *mut u8, bytes.as_ptr(), self.len, true);
        crate::watch::wrote(self.dst, self.len);
        // Title memory that is not all there was left alone.
        let mut there = vec![0u8; self.len];
        (read_into(self.dst as *const u8, &mut there) && there == bytes).then_some(bytes)
    }
}

/// Whether a copy waits for flights before its submission is prepared: not;
/// yes, as it takes a source on the CPU that they may write; or only if
/// another step of the submission reads its destination on the CPU.
pub(super) enum Waits {
    No,
    ForReaders,
    Yes,
}

/// Whether a step of `runs` reads one of `ranges` on the CPU.
pub(super) fn read_by(runs: &[&HostList], mut ranges: Vec<(usize, usize)>) -> bool {
    join_ranges(&mut ranges, []);
    runs.iter().any(|list| {
        let deferred = list.deferred();
        deferred.copies.iter().enumerate().any(|(i, step)| match step {
            &Step::Copy(_, src, len) => touches(&ranges, src, src + len),
            // (Not a fill whose slot shows the host copy: `super::direct`.)
            &Step::Fill(_, src, len, _) => touches(&ranges, src, src + len) && !deferred.direct.kept(i),
            Step::Texture(staging) => {
                let (at, len) = staging.memory();
                touches(&ranges, at, at + len)
            }
            Step::Host(_, (from, to)) => touches(&ranges, *from, *to),
            Step::Placed(p) => p.from.is_some() && touches(&ranges, p.src, p.src + p.len),
            _ => false,
        })
    })
}

/// Everything recorded so far is done, and seen, before what follows.
///
/// # Safety
/// An open list.
unsafe fn wait_for_all(host: &Host, list: &ID3D12GraphicsCommandList) {
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    let enhanced = *ENHANCED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    });
    // SAFETY: the caller's.
    unsafe {
        if enhanced && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() {
            let all = [D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            }];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: all.as_ptr(),
                },
            }]);
            return;
        }
        let alias = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    pResourceAfter: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        let uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        list.ResourceBarrier(&[alias, uav]);
    }
}

/// The host copy of `[src, src + len)` if shaders write it: what it holds at
/// a place in a list is not what title memory holds at submission.
fn shaders_own(src: usize, len: usize) -> Option<std::sync::Arc<Shadow>> {
    crate::shadow::peek(src as u64, len as u64).filter(|s| s.written() && !s.in_place())
}

/// Whether [`HostList::read_back_stored`] is on: only with the structure
/// builder (`VICTORY_BVH_BUILDER=1`, [`crate::pipeline::builder_allowed`]),
/// and not with `VICTORY_STORED_READ_BACK=0`. Read once.
fn stored_read_back() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::pipeline::builder_allowed() && std::env::var_os("VICTORY_STORED_READ_BACK").is_none_or(|v| v != "0")
    })
}

impl HostList {
    /// A copy of `len` bytes at `src` to `dst` that [`HostList::place_copy`]
    /// did not do (the destination has no host copy), out of memory shaders
    /// store into by address ([`crate::memory::stored_copy`]): done on the
    /// card at this place of the list, out of the copy they store into, into
    /// a read-back buffer that goes into title memory once the list has run
    /// ([`HostList::defer_read_back`], as texture read-backs do). `false` if
    /// it is not such a copy, or the switch is off: it is done at submission,
    /// as before.
    ///
    /// Why: the structure builder stores a new structure's compacted size
    /// into a slot of a small buffer by address; the title copies each slot
    /// into a buffer of its own and reads that. Done at submission, the copy
    /// read title memory before the builder had stored there: the title took
    /// memory of another structure's size and copied the new one into it,
    /// over its neighbours, and ray traversal walked broken structures to the
    /// loop limit (a third of the copies in that fork's runs bvh-trace and
    /// bvh-trace-norelay; in bvh-read-watch-3 all 2,000 copies out of the
    /// slots' buffer, 8 bytes each, were done by the CPU at submission).
    ///
    /// Source: nightmarecatt/VIctory-NVIDIA 0dbb9054, a port of cgbj-fork
    /// 09ea9ed6. Only with `VICTORY_BVH_BUILDER=1` ([`stored_read_back`]);
    /// `VICTORY_STORED_READ_BACK=0` turns it off then. At most 64 KiB.
    pub(crate) fn read_back_stored(&self, dst: usize, src: usize, len: usize) -> bool {
        if !stored_read_back() || len > 64 << 10 {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        if crate::shadow::peek(dst as u64, len as u64).is_some_and(|s| !s.in_place()) {
            return false;
        }
        let Some(from) = crate::memory::stored_copy(src as u64, len as u64) else {
            return false;
        };
        let Some(buffer) = host.read_back_buffer(len as u64) else {
            return false;
        };
        // SAFETY: an open list; the copy's buffer lives in `crate::memory`
        // as long as the run, the read-back buffer as long as the list (it
        // is kept with the read-back); ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&buffer, 0, &from.buffer, from.offset(src as u64), len as u64);
        }
        self.defer_read_back(buffer, dst as *mut u8, [len, 1, len]);
        static DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = DONE.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                n,
                dst = format_args!("{dst:#x}"),
                src = format_args!("{src:#x}"),
                len,
                "a copy out of memory shaders store into by address is read back after its list (VICTORY_STORED_READ_BACK=0: at submission)"
            );
        }
        true
    }

    /// Copies `len` bytes of title memory at `src` to `dst`, at this place of
    /// the list (see the file). `false` if it is to be done at submission.
    pub(crate) fn place_copy(&self, dst: usize, src: usize, len: usize) -> bool {
        if !on() {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        let Some(to) = crate::shadow::peek(dst as u64, len as u64).filter(|s| !s.in_place()) else {
            return false;
        };
        let own = shaders_own(src, len);
        let scratch = match &own {
            Some(_) => None,
            None if len <= MOST => match self.scratch_at(len as u64) {
                Some(scratch) => Some(scratch),
                None => return false,
            },
            None => return false,
        };
        let at = to.offset(dst as u64);
        // What the title's CPU wrote around and under it so far goes first.
        to.refresh(self, dst as u64, len as u64);
        // SAFETY (both): an open list; live buffers (the list holds the
        // copies and its scratch memory), ranges inside them.
        unsafe { wait_for_all(host, &self.list) };
        match (&own, &scratch) {
            (Some(from), _) => {
                from.refresh(self, src as u64, len as u64);
                let offset = from.offset(src as u64);
                if from.buffer.as_raw() == to.buffer.as_raw() {
                    let Some(between) = self.between(host, len as u64) else {
                        return false;
                    };
                    unsafe {
                        self.list.CopyBufferRegion(&between, 0, &from.buffer, offset, len as u64);
                        self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                        wait_for_all(host, &self.list);
                        self.list.CopyBufferRegion(&to.buffer, at, &between, 0, len as u64);
                    }
                } else {
                    unsafe { self.list.CopyBufferRegion(&to.buffer, at, &from.buffer, offset, len as u64) };
                }
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
            (None, Some((from, offset, _))) => unsafe {
                self.list.CopyBufferRegion(&to.buffer, at, from, *offset, len as u64);
            },
            (None, None) => return false,
        }
        unsafe { wait_for_all(host, &self.list) };
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        to.gpu_writes(self, dst as u64, len as u64);
        let mut deferred = self.deferred();
        if snapshot() {
            deferred.placed.written.push((dst, dst + len, to.clone()));
        }
        deferred.copies.push(Step::Placed(Placed {
            dst,
            src,
            len,
            shadow: to,
            from: scratch.map(|s| s.2 as usize),
        }));
        deferred.title_written(&self.refreshed_gen);
        self.changed_something();
        true
    }

    /// For a constant buffer of `len` bytes of title memory at `src`, with
    /// [`snapshot`]: if a copy at its place earlier in this recording wrote
    /// all of them last, a buffer that holds them as the card has them here
    /// (readable as constants), and their address on the card. `None`: they
    /// are filled at submission, as before.
    pub(crate) fn place_constant(&self, src: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
        if len == 0 || !on() || !snapshot() {
            return None;
        }
        let host = host()?;
        let end = src.checked_add(len)?;
        let room = (len as u64).next_multiple_of(256);
        let (from, ready) = {
            let mut deferred = self.deferred();
            let from = last_cover(&deferred.placed.written, src, end)?.clone();
            let (start, bytes) = from.span();
            if from.in_place() || (src as u64) < start || end as u64 > start + bytes {
                return None;
            }
            let ready = match &mut deferred.placed.buffer {
                Some((buffer, cap, used)) if *used + room <= *cap => {
                    let at = *used;
                    *used += room;
                    Some((buffer.clone(), at))
                }
                _ => None,
            };
            (from, ready)
        };
        let (buffer, at) = match ready {
            Some(ready) => ready,
            None => {
                let cap = room.max(SNAPSHOT_BUFFER);
                let buffer = host.uav_buffer(cap)?;
                name(&buffer, || "constants read at a copy's place".into());
                self.keep(&buffer);
                self.deferred().placed.buffer = Some((buffer.clone(), cap, room));
                (buffer, 0)
            }
        };
        SNAPSHOT_STATS[0].fetch_add(1, Ordering::Relaxed);
        SNAPSHOT_STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        self.note_op(|| format!("constants of {len} bytes at {src:#x} read at a copy's place (VICTORY_PLACED_SNAPSHOT)"));
        let (read, dest) = (D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: an open list; the buffer is the list's until it is reset
        // (kept), `from` a live host copy (the copy's step holds it) that
        // holds `[src, end)`, and `at..at + len` lies in the buffer. The
        // buffer is promoted from the common state by its first copy, and
        // left readable after each.
        unsafe {
            if at > 0 {
                self.list.ResourceBarrier(&[transition(&buffer, read, dest)]);
            }
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&buffer, at, &from.buffer, from.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&buffer, dest, read)]);
            let gpu = buffer.GetGPUVirtualAddress() + at;
            Some((buffer, gpu))
        }
    }

    /// For a copy of `[src, src + len)` into a texture: a buffer (readable by
    /// copies) that holds what shaders wrote there, at this place of the list.
    /// `None` where shaders do not write it.
    pub(crate) fn place_source(&self, src: usize, len: usize) -> Option<ID3D12Resource> {
        if !on() {
            return None;
        }
        let host = host()?;
        let from = shaders_own(src, len)?;
        let between = self.between(host, len as u64)?;
        from.refresh(self, src as u64, len as u64);
        STATS[3].fetch_add(1, Ordering::Relaxed);
        // SAFETY: an open list; live buffers, ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&between, 0, &from.buffer, from.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            wait_for_all(host, &self.list);
        }
        Some(between)
    }

    /// A buffer on the card for this recording alone.
    fn between(&self, host: &Host, len: u64) -> Option<ID3D12Resource> {
        let buffer = host.uav_buffer(len.next_multiple_of(1 << 16))?;
        name(&buffer, || "bytes between copies".into());
        self.keep(&buffer);
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    /// The last copy that meets a range is the one that counts, and only if
    /// it wrote all of it ([`super::snapshot`]).
    #[test]
    fn constants_are_read_at_a_copy_only_where_it_wrote_them_last() {
        let written = [(1000, 1512, 'a'), (2000, 2256, 'b'), (1256, 1512, 'c')];
        let cover = |from, to| super::last_cover(&written, from, to).copied();
        assert_eq!(cover(1000, 1256), Some('a'));
        // A later copy over part of the first.
        assert_eq!(cover(1256, 1512), Some('c'));
        assert_eq!(cover(1300, 1400), Some('c'));
        assert_eq!(cover(1000, 1512), None, "the last one leaves some of it out");
        assert_eq!(cover(2000, 2256), Some('b'));
        assert_eq!(cover(1990, 2010), None);
        assert_eq!(cover(2256, 2300), None, "none meets it");
        assert_eq!(cover(0, 1000), None);
        assert!(super::last_cover::<()>(&[], 0, 1).is_none());
        // A copy on the CPU over a byte of the second takes it away; the
        // others are kept (and read through).
        let mut left = written.to_vec();
        super::forget_under(&mut left, 2255, 2260);
        assert_eq!(left, [(1000, 1512, 'a'), (1256, 1512, 'c')]);
        super::forget_under(&mut left, 1512, 2000);
        assert_eq!(left.len(), 2, "next to them, not over them");
        super::forget_under(&mut left, 1300, 1301);
        assert_eq!(super::last_cover(&left, 1300, 1400), None, "both go");
    }

    /// What copies with two sides cost to make (ignored: a measurement for
    /// `VICTORY_CARD_ALL`): buffers of 64 KiB on the card and in the PC's
    /// memory.
    #[test]
    #[ignore]
    fn small_buffers_cost() {
        let Some(host) = super::host() else {
            return;
        };
        const N: usize = 1000;
        let used = || host.video_memory().map_or(0, |m| m[1] >> 20);
        let before = used();
        let t = std::time::Instant::now();
        let card: Vec<_> = (0..N).map(|_| host.uav_buffer(1 << 16)).collect();
        let card_us = t.elapsed().as_micros() as f64 / N as f64;
        let after = used();
        let t = std::time::Instant::now();
        let pc: Vec<_> = (0..N).map(|_| host.shared_buffer(1 << 16)).collect();
        let pc_us = t.elapsed().as_micros() as f64 / N as f64;
        println!(
            "{N} buffers of 64 KiB: on the card {card_us:.0} us each, {} MB of its memory; in the PC's memory {pc_us:.0} us each",
            after.saturating_sub(before)
        );
        drop((card, pc));
    }
}
