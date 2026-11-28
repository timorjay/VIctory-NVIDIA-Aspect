//! Our hash and compare passes over copies in the card's memory recorded
//! as one `ExecuteIndirect` per list (`VICTORY_CARD_INDIRECT=1`; off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs).
//!
//! Each pass ([`super::card_pass`]) was recorded as a root SRV (the copy's
//! card side), a root UAV (its hashes), six root constants and a dispatch:
//! about 920 passes a frame, four calls into the runtime each, on the
//! submitting thread (part of the 10.6 ms a frame of "copies in the card's
//! memory: the list" in the brief's capture). With the switch the same
//! arguments are written, one record per dispatch in the same order, into
//! an upload buffer of the list's own, and the list gets one
//! `ExecuteIndirect` over them, with a command signature of exactly those
//! four arguments for [`super::CARD_COMPARE`]'s root signature
//! (`RootConstants(6, b0)` at 0, `SRV(t0)` at 1, `UAV(u0)` at 2; `UAV(u1)`,
//! the results, at 3 is set once beside it as before). Root SRVs and UAVs
//! and root constants may all be changed by a command signature of a
//! compute root signature, so no argument had to be reshaped.
//!
//! The card does the same dispatches in the same order with the same
//! arguments: no barrier was recorded between the passes before either. A
//! list whose record buffer cannot be made has its passes recorded one by
//! one, as without the switch.
//!
//! Idea: docs/cpu-research/16-emulator-mirrors.md, design 2 (shadPS4 #5100
//! and Xenia record their uploads as one batch per submission; none uses
//! `ExecuteIndirect` for it). Not measured: a command that changes root
//! views costs the card a little on NVIDIA; compare the card's time per
//! frame (`card_clock_line`) with `VICTORY_AB=23,VICTORY_CARD_INDIRECT`.

use super::*;

/// Whether the passes go as one `ExecuteIndirect` per list.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_CARD_INDIRECT")
}

/// One dispatch's arguments as the command signature reads them.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Record {
    /// Root parameter 1: the copy's card side.
    now: u64,
    /// Root parameter 2: the hashes of its pieces.
    hashes: u64,
    /// Root parameter 0.
    constants: [u32; 6],
    /// `D3D12_DISPATCH_ARGUMENTS`.
    groups: [u32; 3],
    /// (The views at multiples of 8 bytes.)
    _pad: u32,
}

const STRIDE: usize = std::mem::size_of::<Record>();
const _: () = assert!(STRIDE == 56);

/// Since the last frame-rate line: `ExecuteIndirect` calls, the dispatches
/// in them, lists recorded one by one for want of a record buffer.
static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The command signature and the lists' record buffers, in [`CardWork`].
#[derive(Default)]
pub(super) struct Tables {
    /// Made at the first use; `Err` if it could not be.
    signature: Option<Result<ID3D12CommandSignature, ()>>,
    /// Per list of ours (by its pointer): its record buffer, mapped, and how
    /// many records it holds. A list is recorded again only once its last
    /// run has finished, and so is its buffer written again.
    buffers: Vec<(usize, ID3D12Resource, *mut u8, usize)>,
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used under
// the lock `CardWork` keeps them in (lists recorded on the send thread too,
// `card_rec`).
unsafe impl Send for Tables {}

impl Tables {
    /// The command signature, made the first time.
    fn signature(&mut self, device: &ID3D12Device, root: &ID3D12RootSignature) -> Option<&ID3D12CommandSignature> {
        self.signature
            .get_or_insert_with(|| {
                let args = [
                    D3D12_INDIRECT_ARGUMENT_DESC {
                        Type: D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW,
                        Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                            ShaderResourceView: D3D12_INDIRECT_ARGUMENT_DESC_0_3 { RootParameterIndex: 1 },
                        },
                    },
                    D3D12_INDIRECT_ARGUMENT_DESC {
                        Type: D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW,
                        Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                            UnorderedAccessView: D3D12_INDIRECT_ARGUMENT_DESC_0_4 { RootParameterIndex: 2 },
                        },
                    },
                    D3D12_INDIRECT_ARGUMENT_DESC {
                        Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                        Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                            Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                                RootParameterIndex: 0,
                                DestOffsetIn32BitValues: 0,
                                Num32BitValuesToSet: 6,
                            },
                        },
                    },
                    D3D12_INDIRECT_ARGUMENT_DESC {
                        Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                        ..Default::default()
                    },
                ];
                let desc = D3D12_COMMAND_SIGNATURE_DESC {
                    ByteStride: STRIDE as u32,
                    NumArgumentDescs: args.len() as u32,
                    pArgumentDescs: args.as_ptr(),
                    NodeMask: 0,
                };
                let mut signature: Option<ID3D12CommandSignature> = None;
                // SAFETY: the description and its arguments live through the
                // call; the root signature is the compare's own.
                let made = unsafe { device.CreateCommandSignature(&desc, root, &mut signature) };
                match (made, signature) {
                    (Ok(()), Some(signature)) => {
                        tracing::info!("our passes over copies in the card's memory go as one ExecuteIndirect a list (VICTORY_CARD_INDIRECT)");
                        Ok(signature)
                    }
                    (made, _) => {
                        tracing::warn!(error = ?made.err(), "no command signature for our passes over copies in the card's memory: recorded one by one");
                        Err(())
                    }
                }
            })
            .as_ref()
            .ok()
    }

    /// `list`'s record buffer, holding at least `records`.
    fn buffer(&mut self, host: &Host, list: &ID3D12GraphicsCommandList, records: usize) -> Option<(&ID3D12Resource, *mut u8)> {
        let key = list.as_raw() as usize;
        let at = match self.buffers.iter().position(|b| b.0 == key) {
            Some(at) if self.buffers[at].3 >= records => at,
            found => {
                let room = records.next_power_of_two().max(1024);
                let (buffer, data) = host.upload_buffer((room * STRIDE) as u64)?;
                name(&buffer, || "our passes over copies in the card's memory, their arguments".into());
                // (The one it replaces was this list's, whose last run has
                // finished.)
                let made = (key, buffer, data, room);
                match found {
                    Some(at) => {
                        self.buffers[at] = made;
                        at
                    }
                    None => {
                        self.buffers.push(made);
                        self.buffers.len() - 1
                    }
                }
            }
        };
        let (_, buffer, data, _) = &self.buffers[at];
        Some((buffer, *data))
    }
}

/// The root constants and groups of each dispatch of one pass of
/// [`super::CARD_COMPARE`] over `span`'s pieces (`mode` as the shader's
/// `compare`): a group per piece, in parts a dispatch can hold.
pub(super) fn parts(span: &crate::shadow::CardSpan, size: u32, at: u32, mode: u32) -> impl Iterator<Item = ([u32; 6], u32)> {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let span = *span;
    (0..span.pieces).step_by(MOST as usize).map(move |done| {
        let n = (span.pieces - done).min(MOST);
        ([span.first + done, span.skew, size, n, (at + done) * 4, mode], n)
    })
}

/// The passes of one list of ours: recorded as they come, or kept for one
/// `ExecuteIndirect` ([`on`]).
pub(super) struct Passes {
    records: Option<Vec<Record>>,
    views: (u64, u64),
}

impl Passes {
    /// For a list with the compare's root signature and pipeline set.
    pub(super) fn new(table: bool) -> Self {
        Self {
            records: table.then(Vec::new),
            views: (0, 0),
        }
    }

    /// The next passes read the copy's card side `now` and its `hashes`.
    ///
    /// # Safety
    /// As [`super::card_pass`].
    pub(super) unsafe fn bind(&mut self, list: &ID3D12GraphicsCommandList, now: &ID3D12Resource, hashes: &ID3D12Resource) {
        // SAFETY: live buffers.
        let views = unsafe { (now.GetGPUVirtualAddress(), hashes.GetGPUVirtualAddress()) };
        if self.records.is_some() {
            self.views = views;
        } else {
            // SAFETY: the caller's.
            unsafe {
                list.SetComputeRootShaderResourceView(1, views.0);
                list.SetComputeRootUnorderedAccessView(2, views.1);
            }
        }
    }

    /// One pass over `span`'s pieces, as [`super::card_pass`].
    ///
    /// # Safety
    /// As [`super::card_pass`], after [`Passes::bind`].
    pub(super) unsafe fn pass(&mut self, list: &ID3D12GraphicsCommandList, span: &crate::shadow::CardSpan, size: u32, at: u32, mode: u32) {
        match &mut self.records {
            Some(records) => records.extend(parts(span, size, at, mode).map(|(constants, n)| Record {
                now: self.views.0,
                hashes: self.views.1,
                constants,
                groups: [n, 1, 1],
                _pad: 0,
            })),
            // SAFETY: the caller's.
            None => unsafe { card_pass(list, span, size, at, mode) },
        }
    }

    /// The passes kept go into the list: one `ExecuteIndirect`, or, with no
    /// signature or buffer for it, one by one.
    ///
    /// # Safety
    /// As [`super::card_pass`]; `root` is the list's root signature, and
    /// the list's last run has finished.
    pub(super) unsafe fn finish(self, host: &Host, list: &ID3D12GraphicsCommandList, root: &ID3D12RootSignature, tables: &mut Tables) {
        let Some(records) = self.records else {
            return;
        };
        if records.is_empty() {
            return;
        }
        let signature = tables.signature(&host.device, root).cloned();
        let buffer = signature.as_ref().and_then(|_| tables.buffer(host, list, records.len()));
        match (signature, buffer) {
            (Some(signature), Some((buffer, data))) => {
                // SAFETY: the buffer holds `records` (`Tables::buffer`) and
                // the card is done with it (the caller's); an upload heap's
                // buffer is in a state that includes indirect arguments.
                unsafe {
                    std::ptr::copy_nonoverlapping(records.as_ptr().cast::<u8>(), data, records.len() * STRIDE);
                    list.ExecuteIndirect(&signature, records.len() as u32, buffer, 0, None, 0);
                }
                STATS[0].fetch_add(1, Ordering::Relaxed);
                STATS[1].fetch_add(records.len() as u64, Ordering::Relaxed);
            }
            _ => {
                STATS[2].fetch_add(1, Ordering::Relaxed);
                for r in &records {
                    // SAFETY: the caller's.
                    unsafe {
                        list.SetComputeRootShaderResourceView(1, r.now);
                        list.SetComputeRootUnorderedAccessView(2, r.hashes);
                        list.SetComputeRoot32BitConstants(0, 6, r.constants.as_ptr().cast(), 0);
                        list.Dispatch(r.groups[0], 1, 1);
                    }
                }
            }
        }
    }
}

/// The frame-rate line's (diagnostics).
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [calls, records, by_one] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if calls + by_one == 0.0 {
        return;
    }
    tracing::info!(
        "our passes over copies in the card's memory per frame: {calls:.1} ExecuteIndirect calls over {records:.0} dispatches, {by_one:.1} \
         lists recorded one by one (VICTORY_CARD_INDIRECT is {})",
        if on() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::{Record, STRIDE, parts};
    use crate::shadow::CardSpan;

    /// The dispatches as the pass recorded them one by one before.
    fn as_before(span: &CardSpan, size: u32, at: u32, mode: u32) -> Vec<([u32; 6], u32)> {
        const MOST: u32 = windows::Win32::Graphics::Direct3D12::D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
        let mut out = Vec::new();
        let mut done = 0;
        while done < span.pieces {
            let n = (span.pieces - done).min(MOST);
            out.push(([span.first + done, span.skew, size, n, (at + done) * 4, mode], n));
            done += n;
        }
        out
    }

    /// The same dispatches, with the same constants, in the same order, for
    /// spans of none, a few and more pieces than a dispatch holds.
    #[test]
    fn parts_are_the_dispatches_a_pass_recorded() {
        for pieces in [0, 1, 7, 65_534, 65_535, 65_536, 200_000] {
            let span = CardSpan {
                from: 5,
                to: 9,
                first: 3,
                pieces,
                skew: 4096,
            };
            for mode in [0, 1, 2] {
                assert_eq!(parts(&span, 1 << 20, 17, mode).collect::<Vec<_>>(), as_before(&span, 1 << 20, 17, mode));
            }
        }
    }

    #[test]
    fn records_are_laid_out_as_the_signature_reads_them() {
        assert_eq!(STRIDE, 56);
        assert_eq!(std::mem::offset_of!(Record, now), 0);
        assert_eq!(std::mem::offset_of!(Record, hashes), 8);
        assert_eq!(std::mem::offset_of!(Record, constants), 16);
        assert_eq!(std::mem::offset_of!(Record, groups), 40);
    }
}
