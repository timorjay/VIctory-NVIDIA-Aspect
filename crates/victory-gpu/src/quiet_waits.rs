//! The title's waits for every earlier shader write with nothing that writes
//! recorded since the last one (`VICTORY_QUIET_WAITS=1`; off by default;
//! with `VICTORY_AB` naming it, on and off while the title runs).
//!
//! Each of the title's barrier groups, pipeline syncs and barriers on
//! buffers is recorded as a global unordered-access barrier (`crate::list`
//! `barrier_groups`, `sync`, `barrier`): some 875 a frame at the test spot
//! (run check-slowcalls of 2 Dec), where the card drains its work. The
//! title waits after each of its passes, graphics passes too (a texture
//! that a pass drew into and the next one reads), and many of those waits
//! follow draws that write nothing but their targets.
//!
//! A wait orders what was written before it, and what was read before it
//! against what is written after it. Where nothing that writes was
//! recorded since the last wait the list recorded, the first has nothing
//! to order: what was written before that last wait is ordered by it before
//! everything after it. The second matters only for the reads in between
//! (the draws since the last wait) against the writes after it. So with
//! the switch such a wait is not recorded at its place but owed, and
//! recorded right before the first command after it that may write, or at
//! the end of the host list (the list's close, a cut at a wait for a
//! memory value) if none comes. Every read before it is then still ordered
//! before every write after it; the draws in between run on without a
//! drain between them. A wait for nothing at all since the last (the
//! ray-tracing passes that stay off) is `crate::barrier_idle`'s, which
//! leaves it out entirely.
//!
//! What may write, decided at the title's calls (`crate::list`): every call
//! that reaches the host list through `host_list` or `with_state` (copies,
//! clears, resolves, query resolves, value writes, copies of title memory,
//! the list's close and anything not named below), every dispatch that
//! records (with the passes of ours behind it: the light stand-in, the
//! argument clamps), and every draw whose shaders can store to memory: a
//! buffer store or atomic ([`crate::pipeline`]'s `stores`), an image store
//! or atomic, or code that does not decode (`crate::pipeline::shaders_write`);
//! a draw whose shaders are not translated yet counts as writing. What does
//! not: the state setters (tables, constants, views, the pipeline, heaps,
//! index and vertex buffers, the sample mask, and those that set state on
//! the host list: topology, viewports, scissors, the blend factor, the
//! stencil reference, depth bounds, the targets), the title's barriers
//! themselves (their texture transitions order what they name), and the
//! draws that store nothing.
//!
//! What such a draw records besides is ordered without the title's wait:
//! - its render target and depth writes: a title texture's host copy is
//!   moved to the state each use needs before the use (`crate::list`
//!   `Use`, the census line "title textures moved to the state a use
//!   needs"), and a later read through a view or a copy out of it stands
//!   behind that transition, which orders the draw's writes; an
//!   unordered-access barrier does not order them in D3D12 at all;
//! - the steps of ours in front of it: texture uploads and detiling into
//!   the texture's host copy or a buffer of their own, constants copied at
//!   the draw's place into a buffer of their own, argument clamps into the
//!   list's scratch buffer: each moves what it writes to the state its
//!   reader needs, and the constants bring a wait of their own as well;
//! - the clamps' and the launch stage's charges to the list's budget:
//!   atomic adds, in any order (the clamps keep their own waits), read by
//!   the copy at the list's close, which stands behind an owed wait (the
//!   close records it first).
//!
//! A new host list (a reset, a cut at a wait or after a value write) starts
//! as written: its first wait is recorded.
//!
//! The cost on the recording threads: a load (and, after a wait, a store)
//! of a byte of the list's at each call that records; with the switch on,
//! or in diagnostics builds, a look at the bound pipeline's translations at
//! the first draw after each pipeline set, while nothing has written since
//! the last wait. A wait owed is one barrier, as it was.
//!
//! Counted in diagnostics builds, on the line "waits for every earlier
//! shader write": the title's waits found with nothing written since the
//! last (whether or not the switch is on), those left out at their place,
//! and the owed waits recorded later. What the switch saves the card is the
//! second less the third.
//!
//! After 101Leafy's `VICTORY_QUIET_WAITS` in trustno1-coder/VIctory-NVIDIA
//! (ccf92026, 432bca45; GPL-3.0), where such a wait is left out entirely:
//! that drops the order of the reads before it against the writes after it
//! (a pass that draws from a buffer, then a dispatch that writes it). Here
//! it is owed instead. Upstream's leaves out the argument clamps' own waits
//! too; these are as they were.

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// Whether the title's waits after nothing that writes are owed instead of
/// recorded (asked at each wait, so that `VICTORY_AB` can turn it on and
/// off).
fn on() -> bool {
    crate::asked!("VICTORY_QUIET_WAITS")
}

/// Whether the draws are looked at: always in diagnostics builds (for the
/// count), else only with the switch.
fn tracked() -> bool {
    cfg!(feature = "diagnostics") || on()
}

/// Something that may write was recorded since the last wait the host list
/// recorded (or the host list is new).
const WROTE: u8 = 1;
/// A wait of the title's is owed: recorded before the next command that may
/// write, or at the end of the host list.
const OWED: u8 = 2;
/// Whether the draws with the pipeline bound now write is known ...
const KNOWN: u8 = 4;
/// ... and what it is.
const WRITES: u8 = 8;

/// Of one title list. A list is recorded by one thread at a time: plain
/// loads and stores (atomic only for the shared reference).
pub(crate) struct Quiet(AtomicU8);

impl Default for Quiet {
    fn default() -> Self {
        Quiet(AtomicU8::new(WROTE))
    }
}

impl Quiet {
    /// A new host list: its first wait is recorded, and nothing is owed.
    pub(crate) fn fresh(&self) {
        self.0.store(WROTE, Relaxed);
    }

    /// The pipeline bound changed: its draws are looked at anew.
    pub(crate) fn pipeline(&self) {
        let bits = self.0.load(Relaxed);
        if bits & KNOWN != 0 {
            self.0.store(bits & !(KNOWN | WRITES), Relaxed);
        }
    }

    /// A command that may write is about to be recorded into `list` (or the
    /// list ends): an owed wait first.
    pub(crate) fn writes(&self, list: &HostList) {
        let bits = self.0.load(Relaxed);
        if bits & (WROTE | OWED) == WROTE {
            return;
        }
        if bits & OWED != 0 {
            record(list);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsPaid, 1);
        }
        self.0.store((bits & !OWED) | WROTE, Relaxed);
    }

    /// The host list ends (closed at a cut): an owed wait is recorded.
    pub(crate) fn ends(&self, list: &HostList) {
        if self.0.load(Relaxed) & OWED != 0 {
            self.writes(list);
        }
    }

    /// A draw is about to be recorded into `list` with the pipeline bound
    /// now; `writes` tells whether its shaders can store (`None`: not known
    /// yet, which counts as writing).
    pub(crate) fn draw(&self, list: &HostList, writes: impl FnOnce() -> Option<bool>) {
        let bits = self.0.load(Relaxed);
        if bits & WROTE != 0 || !tracked() {
            return;
        }
        let writes = if bits & KNOWN != 0 {
            bits & WRITES != 0
        } else {
            match writes() {
                Some(w) => {
                    self.0.store(bits | KNOWN | if w { WRITES } else { 0 }, Relaxed);
                    w
                }
                None => true,
            }
        };
        if writes {
            self.writes(list);
        }
    }

    /// One of the title's waits for every earlier shader write: whether it
    /// is recorded at its place (else it is owed).
    pub(crate) fn wait(&self) -> bool {
        let bits = self.0.load(Relaxed);
        if bits & WROTE != 0 {
            // Recorded: nothing written since, and nothing owed (a write
            // paid what was).
            self.0.store(bits & !WROTE, Relaxed);
            return true;
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WaitsQuiet, 1);
        if !on() {
            // Recorded here, it is also what was owed (turned off since).
            self.0.store(bits & !OWED, Relaxed);
            return true;
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WaitsOwed, 1);
        self.0.store(bits | OWED, Relaxed);
        false
    }
}

/// An unordered-access barrier on everything, into `list`.
fn record(list: &HostList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    // SAFETY: an open list (owed waits are paid before its close).
    unsafe { list.list.ResourceBarrier(&[barrier]) };
}
