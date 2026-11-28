//! A second copy queue, for the fetches of what shaders wrote to copies in
//! the card's memory that still went over the drawing queue
//! (`VICTORY_FETCH_QUEUE2=1`; off by default; `VICTORY_AB` flips it while the
//! title runs: each fetch takes one way or the other, whole).
//!
//! After stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0040
//! (`0040-async-submit-defaults.patch`), which turns on the fork's
//! `VICTORY_QUEUE2=3` (fxceless/victory-fork f85101b, `queue2.rs`): two copy
//! queues, each with a fence of its own, so that neither stands behind the
//! other or behind the drawing queue. Their "down" lane takes the fetches
//! (with the relay the fetch had stood behind every flight sent since: 114-157
//! ms a frame of the landing thread's 176-229 there, their run 118); the "up"
//! lane takes the title bytes sent up to copies in the card's memory, which the
//! drawing queue waits for. The fences cross: a job of a lane waits on its
//! queue for a value already signalled on the drawing queue, and the drawing
//! queue waits for a job of the up lane already sent, so each wait's partner
//! lies ahead of it and none can stand for ever. Only buffers go that way.
//!
//! In this tree the relay's fetch has a copy queue of its own already
//! (`VICTORY_RELAY_COPY=1`, which the launcher sets), and the sends go up on
//! another one with `VICTORY_SEND_DMA=1` (the drawing queue waits for its
//! fence), each with its own fence. What was left on the drawing queue is the
//! fetch of [`Host::card_back`]: a submission settled on the submitting
//! thread (no relay, or `VICTORY_LATE_WAIT=1`). With this switch that fetch
//! goes to a copy queue of this module's, which first waits on the card for
//! the drawing queue's fence to reach the value the CPU has already waited
//! for (the crossed fence, as the source's down lane does), then copies;
//! the submitting thread waits for this queue's fence. Nothing goes to the
//! drawing queue, so neither `sender::drain` nor a new value of the drawing
//! queue's fence is needed, and later work on the drawing queue does not stand
//! behind the fetch. The source says of this same path: nothing is gained
//! when the card has run everything already; it is the path the relay uses,
//! in the plainest run there is. Measured here: nothing (no card).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use super::{Host, Prelude, name};

/// Whether [`Host::card_back`]'s fetch goes to this module's copy queue.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_FETCH_QUEUE2")
}

struct Lane {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: HANDLE,
    list: Prelude,
    /// The last value signalled on `fence`.
    sent: u64,
}

// SAFETY: D3D12 objects (free-threaded) and an event, used under the lock.
unsafe impl Send for Lane {}

static LANE: Mutex<Option<Lane>> = Mutex::new(None);
/// It could not be made: the drawing queue fetches, as without the switch.
static BROKEN: AtomicBool = AtomicBool::new(false);

/// Since the last line: fetches, their bytes, microseconds the submitting
/// thread waited for them, fetches that went over the drawing queue because
/// the queue could not be made.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn make(host: &Host) -> windows::core::Result<Lane> {
    // SAFETY: plain object creation.
    unsafe {
        let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
            ..Default::default()
        })?;
        name(&queue, || "victory: fetches of what shaders wrote, beside the drawing queue (VICTORY_FETCH_QUEUE2)".into());
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
        let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
        list.Close()?;
        Ok(Lane {
            queue,
            fence: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
            event: CreateEventW(None, false, false, None)?,
            list: (allocator, list),
            sent: 0,
        })
    }
}

/// Copies on this module's copy queue what `record` records (buffer copies
/// only: `CopyBufferRegion`, of `bytes` bytes in all), once the drawing
/// queue's `fence` has reached `after` on the card, and returns when they are
/// done. `after` must have been signalled on the drawing queue already (the
/// callers have waited for it). `None`: there is no such queue (it could not
/// be made); nothing was recorded, and the caller fetches as before.
pub(super) fn fetch(
    host: &Host,
    fence: &ID3D12Fence,
    after: u64,
    bytes: u64,
    record: impl FnOnce(&ID3D12GraphicsCommandList),
) -> Option<windows::core::Result<()>> {
    if BROKEN.load(Ordering::Relaxed) {
        STATS[3].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let mut lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
    if lane.is_none() {
        match make(host) {
            Ok(made) => *lane = Some(made),
            Err(e) => {
                tracing::warn!(error = %e, "no second copy queue (VICTORY_FETCH_QUEUE2): fetches go over the drawing queue");
                BROKEN.store(true, Ordering::Relaxed);
                STATS[3].fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
    }
    let lane = lane.as_mut()?;
    let waiting = std::time::Instant::now();
    // SAFETY: the list's last run was waited for below (one fetch at a time,
    // under the lock); the caller's buffers; our queue, fence and event, and
    // the drawing queue's fence, a live object of the same device.
    let ran = unsafe {
        (|| -> windows::core::Result<()> {
            let (allocator, list) = &lane.list;
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            record(list);
            list.Close()?;
            // The crossed fence: behind the drawing queue's work up to `after`.
            if after != 0 {
                lane.queue.Wait(fence, after)?;
            }
            lane.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            lane.sent += 1;
            lane.queue.Signal(&lane.fence, lane.sent)?;
            if lane.fence.GetCompletedValue() < lane.sent {
                lane.fence.SetEventOnCompletion(lane.sent, lane.event)?;
                WaitForSingleObject(lane.event, INFINITE);
            }
            Ok(())
        })()
    };
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(bytes, Ordering::Relaxed);
    STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(ran)
}

/// The frame line, once the switch was ever on.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let s: Vec<f64> = STATS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if !on() && s.iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(
        "fetches of what shaders wrote on a second copy queue per frame (VICTORY_FETCH_QUEUE2 is {}): {:.1}, {:.2} MB, the \
         submitting thread waited {:.2} ms for them; {:.1} went over the drawing queue for want of the queue",
        if on() { "on" } else { "off" },
        s[0],
        s[1] / (1 << 20) as f64,
        s[2] / 1000.0,
        s[3],
    );
}

#[cfg(test)]
mod tests {
    /// The second copy queue copies a buffer of the card's into the PC's
    /// memory behind a value of another queue's fence already reached.
    #[test]
    fn the_second_copy_queue_fetches_behind_the_drawing_queues_fence() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some((from, data)) = host.shared_buffer(1 << 16) else {
            return;
        };
        let Some((to, back)) = host.shared_buffer(1 << 16) else {
            return;
        };
        // SAFETY: the mappings of 64 KiB each; nothing reads `back` before
        // the fetch has returned.
        unsafe {
            for i in 0..1 << 16 {
                data.add(i).write((i * 13 + i / 509) as u8);
            }
        }
        // A fence of the test's own, at 1 (as a drawing queue's would be).
        // SAFETY: plain object creation and a signal from the CPU.
        let fence: windows::Win32::Graphics::Direct3D12::ID3D12Fence =
            unsafe { host.device.CreateFence(0, windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE) }.unwrap();
        // SAFETY: as above.
        unsafe { fence.Signal(1) }.unwrap();
        let ran = super::fetch(host, &fence, 1, 1 << 16, |list| {
            // SAFETY: live buffers of 64 KiB.
            unsafe { list.CopyBufferRegion(&to, 0, &from, 0, 1 << 16) };
        });
        let Some(ran) = ran else {
            return;
        };
        ran.unwrap();
        // SAFETY: the fetch has run.
        let read = unsafe { std::slice::from_raw_parts(back, 1 << 16) };
        assert!(read.iter().enumerate().all(|(i, &b)| b == (i * 13 + i / 509) as u8));
    }
}
