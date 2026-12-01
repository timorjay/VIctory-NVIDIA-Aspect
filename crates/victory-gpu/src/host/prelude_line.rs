//! A late submission's preludes (the texture transitions and twin copies a
//! title list needs before it, `HostList::prelude`) recorded on a thread kept
//! for them while the submitting thread goes on (`VICTORY_PRELUDE_OFF_LINE=1`;
//! off by default; with `VICTORY_AB` naming it, on and off while the title
//! runs: each submission decides). What a prelude does is still decided on
//! the submitting thread, in submission order (`HostList::prelude_work`): the
//! textures' real states and the twins' sides move there, so a later
//! submission's preludes start from them. Only the driver's work moves: the
//! allocator's and list's reset, the barriers, the copies, the close.
//!
//! Ported from readmet3xt-lab/foxhound pull request #89 (open, head
//! 19f84df4, "Preludes recorded on a thread of their own", its
//! `VICTORY_PRELUDE_AWAY`, GPL-3.0); the same idea is Biskwit/VIctory-reloaded
//! 75daf09 (`VICTORY_PRELUDE_OFF_LINE`, GPL-3.0-or-later), where the thread
//! that sends records them. Foxhound's form is taken: its own thread begins
//! at once, so it pays without `VICTORY_SEND_THREAD` too. Measured there: about
//! 226 preludes a frame at some 16 us each of the driver, 8 % of the
//! submitting thread (3.6 ms a frame); with it the submitting thread about 2 ms
//! less (23 of 26 paired windows) and the frame median about 1 ms less (22 of
//! 26; RTX 4070 + Ryzen 5 5600X, with SUBMIT_SPLIT, ASK_FIRST, OFF_LINE). In
//! Biskwit's (i9-12900K + RTX 4090): 35.7 -> 35.2 and 35.4 -> 34.85 ms a frame.
//! The name here is Biskwit's, the switch named in our research's lists.
//!
//! What holds:
//! - A prelude's list object is the same before and after it is recorded: it
//!   takes its place among the submission's lists at once, and the
//!   submission's job ([`sender::Lists`]) waits until every one of its
//!   preludes is recorded before its first `ExecuteCommandLists`, wherever
//!   the job runs. A failed recording ends the run there, after the
//!   submission's fence value is signalled for whoever waits for it.
//! - The allocator's reuse: a prelude is its title list's host side's own,
//!   reset when it is recorded. That host side is recorded again only once
//!   the flight that ran it landed, and its list's reset (`VICTORY_RESET_ASIDE`)
//!   comes after that too: never while the card runs it, nor while it is
//!   being recorded here.
//! - The textures and twins named stay alive: the work holds them.
//! - A submission that names the same list twice records its preludes in
//!   place, as before (one prelude, not recorded twice at once); a submission
//!   that is waited for (not late) too.
//! - The thread records in the order it is handed preludes, so a list's
//!   prelude of an earlier submission is recorded before that of a later one.

use super::*;

/// Whether a late submission's preludes are recorded on their own thread.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_PRELUDE_OFF_LINE")
}

/// Whether the preludes of `runs` (a late submission's lists) are recorded
/// on their own thread: the switch on, and no list named twice.
pub(super) fn here_not(runs: &[&HostList]) -> bool {
    on() && !named_twice(runs.iter().map(|list| std::ptr::from_ref(*list) as usize))
}

/// Whether one of `keys` comes twice.
fn named_twice(keys: impl Iterator<Item = usize>) -> bool {
    let mut seen: Vec<usize> = keys.collect();
    let all = seen.len();
    seen.sort_unstable();
    seen.dedup();
    seen.len() != all
}

/// A list's prelude as decided at submission ([`HostList::prelude_work`]), to
/// be recorded.
pub(super) struct Work {
    pub(super) allocator: ID3D12CommandAllocator,
    pub(super) list: ID3D12GraphicsCommandList,
    /// Reset and left open by the list's reset (`VICTORY_RESET_ASIDE`).
    pub(super) open: bool,
    /// The allocator was taken anew (`VICTORY_ALLOCATOR_TRIM`): no reset.
    pub(super) fresh: bool,
    pub(super) to_copy: Vec<D3D12_RESOURCE_BARRIER>,
    /// The copies (depth texture, twin, whether into the twin).
    pub(super) syncs: Vec<(std::sync::Arc<crate::resource::HostTexture>, std::sync::Arc<crate::resource::Twin>, bool)>,
    pub(super) barriers: Vec<D3D12_RESOURCE_BARRIER>,
    /// The textures `barriers` names, alive until it is recorded.
    #[allow(dead_code)] // held, not read
    pub(super) keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

// SAFETY: D3D12 objects are free-threaded; the barriers borrow resources that
// `syncs` and `keep` hold; a work is recorded by one thread, once.
unsafe impl Send for Work {}

impl Work {
    /// Records the prelude into its list.
    fn record(&self) -> windows::core::Result<()> {
        let (allocator, list) = (&self.allocator, &self.list);
        // SAFETY: the prelude is not executing (its list's last flight
        // landed); the textures are live (held by `self`). A fresh allocator
        // is new and empty; an open list was reset on it already.
        unsafe {
            (if self.open || self.fresh { Ok(()) } else { allocator.Reset() }).and_then(|()| {
                if !self.open {
                    list.Reset(allocator, None)?;
                }
                if !self.to_copy.is_empty() {
                    list.ResourceBarrier(&self.to_copy);
                }
                for (depth, twin, colour) in &self.syncs {
                    record_twin_copy(list, &depth.texture, twin, *colour);
                }
                if !self.barriers.is_empty() {
                    list.ResourceBarrier(&self.barriers);
                }
                list.Close()
            })
        }
    }

    /// Records it on this thread (as `HostList::prelude` always did): the
    /// list to execute.
    pub(super) fn record_here(self) -> Option<ID3D12CommandList> {
        if let Err(e) = self.record() {
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        self.list.cast().ok()
    }

    /// Hands it to the thread kept for preludes: the list to execute, at once,
    /// and its recording to wait for. Recorded here, as [`Work::record_here`],
    /// if the list is no command list (nothing to put among the lists then,
    /// as before).
    pub(super) fn hand(self) -> Option<(ID3D12CommandList, Recording)> {
        let Ok(list) = self.list.cast::<ID3D12CommandList>() else {
            return self.record_here().map(|list| (list, Recording::done()));
        };
        Some((list, record_away(self)))
    }
}

/// A prelude being recorded on the thread kept for them: `None` while it is,
/// then what came of it.
pub(super) struct Recording(std::sync::Arc<(Mutex<Option<Result<(), String>>>, std::sync::Condvar)>);

impl Recording {
    fn done() -> Recording {
        Recording(std::sync::Arc::new((Mutex::new(Some(Ok(()))), std::sync::Condvar::new())))
    }

    /// Until it is recorded: whether it was.
    fn wait(self) -> Result<(), String> {
        let (done, moved) = &*self.0;
        let mut done = done.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(result) = done.take() {
                return result;
            }
            done = moved.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Before a submission's lists go to the queue: until every one of its
/// `preludes` is recorded. The first that could not be: its text.
pub(super) fn wait_all(preludes: Vec<Recording>) -> Result<(), String> {
    if preludes.is_empty() {
        return Ok(());
    }
    let _waiting = crate::timeline::span("sending: waiting for the preludes recorded beside (VICTORY_PRELUDE_OFF_LINE)");
    let began = std::time::Instant::now();
    let mut first = Ok(());
    for recording in preludes {
        let result = recording.wait();
        if first.is_ok() {
            first = result;
        }
    }
    STATS[2].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    first
}

/// Records `work` on the thread kept for preludes; here if there is none.
fn record_away(work: Work) -> Recording {
    type Job = (Work, Recording);
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = OnceLock::new();
    let recording = Recording(std::sync::Arc::new((Mutex::new(None), std::sync::Condvar::new())));
    let told = Recording(recording.0.clone());
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("victory-prelude".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-prelude");
                for (work, told) in jobs {
                    let began = std::time::Instant::now();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.record().map_err(|e| e.to_string())))
                        .unwrap_or_else(|_| Err("recording it panicked".into()));
                    STATS[1].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    let (done, moved) = &*told.0;
                    *done.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                    moved.notify_all();
                }
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    STATS[0].fetch_add(1, Ordering::Relaxed);
    let unsent = match thread {
        Some(send) => send.lock().unwrap_or_else(|e| e.into_inner()).send((work, told)).err().map(|e| e.0),
        None => Some((work, told)),
    };
    if let Some((work, told)) = unsent {
        let result = work.record().map_err(|e| e.to_string());
        *told.0.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    }
    recording
}

/// Since the last frame-rate line: preludes handed to the thread,
/// nanoseconds it recorded, nanoseconds jobs waited for them.
static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// For the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [handed, recorded, waited] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64);
    if handed == 0.0 && !on() {
        return;
    }
    let frames = frames.max(1.0);
    tracing::info!(
        "preludes recorded on their own thread per frame (VICTORY_PRELUDE_OFF_LINE is {}): {:.1}, {:.2} ms recording them, \
         {:.2} ms their submissions waited for them before the lists went",
        if on() { "on" } else { "off" },
        handed / frames,
        recorded / 1e6 / frames,
        waited / 1e6 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::named_twice;

    #[test]
    fn a_list_named_twice_is_found() {
        assert!(!named_twice([1usize, 2, 3].into_iter()));
        assert!(named_twice([1usize, 2, 1].into_iter()));
        assert!(!named_twice(std::iter::empty()));
    }
}
