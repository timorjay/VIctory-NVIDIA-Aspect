//! A census of the textures copied back into title memory ([`super`];
//! diagnostics builds).
//!
//! About 18 read-backs land a frame at the test spot (the read-backs line),
//! and the texture read-backs line gives their time, but not which textures
//! they are, how often each is copied, or what memory each lies in. Each
//! texture copied back is named once, the first time a list copies it: its
//! address and bytes, its description as the title gave it (size, format,
//! levels, layout word and swizzle mode, flags), the host copy's flags, the
//! class of its memory ([`crate::classes`]), what Windows says of its first
//! page (private or a view, protection, how far that run reaches), whether
//! the guards hold any of it and whether the title shows its pages at other
//! addresses. The frame line then gives, per texture, how many copies a
//! frame were recorded at a list's close, landed (taken out of the read-back
//! buffer once the list ran), written into title memory, and dropped stale;
//! and what recording them costs the threads that close the lists (the
//! texture's barrier to the copy-source state and the copies), which no line
//! gave before.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::This;

/// What is counted per texture.
#[derive(Clone, Copy)]
pub(super) enum Step {
    /// A copy into a read-back buffer recorded at a list's close.
    Recorded = 0,
    /// Taken out of its read-back buffer once its list ran.
    Landed = 1,
    /// Tiled and written into title memory.
    Written = 2,
    /// Dropped: the allocation changed before it was written.
    Stale = 3,
}

const STEPS: usize = 4;

/// Per title address: the bytes of the texture named there last, and the
/// counts since the last frame line.
struct Seen {
    bytes: usize,
    counts: [u64; STEPS],
}

static SEEN: Mutex<Option<HashMap<usize, Seen>>> = Mutex::new(None);

/// Since the last frame line: nanoseconds recording copies back at lists'
/// close, the lists that recorded any, and the textures they took.
static RECORDING: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The texture `resource` at `[at, at + bytes)` is to be copied back: named
/// the first time (and again if another texture of another size takes the
/// address).
pub(super) fn first(resource: This, at: usize, bytes: usize, host_flags: u32) {
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen.get_or_insert_with(HashMap::new);
        match seen.get_mut(&at) {
            Some(s) if s.bytes == bytes => return,
            Some(s) => s.bytes = bytes,
            None => {
                seen.insert(at, Seen { bytes, counts: [0; STEPS] });
            }
        }
    }
    let described = crate::resource::texture_census(resource).unwrap_or_default();
    let class = crate::classes::of(at);
    let region = region(at, bytes);
    let guarded = crate::watch::guards_any(at, bytes.max(1));
    let elsewhere = match crate::inplace::other_views(at, at + bytes) {
        Some(views) => views.len().to_string(),
        None => "many".to_owned(),
    };
    tracing::info!(
        address = format_args!("{at:#x}"),
        bytes,
        host_flags = format_args!("{host_flags:#x}"),
        ?class,
        guarded,
        shown_elsewhere = elsewhere,
        "a texture copied back into title memory: {described}; {region}"
    );
}

/// What Windows says of the memory at `at`: whose it is, its protection,
/// and whether that run of alike pages holds all `bytes`.
fn region(at: usize, bytes: usize) -> String {
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size; any address may be asked.
    if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
        return "Windows says nothing of its memory".to_owned();
    }
    let kind = match info.Type {
        MEM_PRIVATE => "private (write-watched if the title's)",
        MEM_MAPPED => "a view (guarded, not write-watched)",
        MEM_IMAGE => "an image",
        _ => "not there",
    };
    let reach = info.BaseAddress as usize + info.RegionSize;
    format!(
        "memory {kind}, protection {:#x}, its run of alike pages {} it",
        info.Protect,
        if reach >= at + bytes { "holds all of" } else { "ends inside" }
    )
}

/// One more copy of the texture at `at` went through `step`.
pub(super) fn count(at: usize, step: Step) {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = seen.as_mut().and_then(|seen| seen.get_mut(&at)) {
        s.counts[step as usize] += 1;
    }
}

/// While it lives, a list's copies back are being recorded at its close
/// (`HostList::textures_back`): its time goes to the census.
pub(crate) struct Recording(std::time::Instant, u64);

impl Recording {
    /// For a list with `textures` to copy back (`None` for none).
    pub(crate) fn start(textures: usize) -> Option<Recording> {
        (textures != 0).then(|| Recording(std::time::Instant::now(), textures as u64))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        RECORDING[0].fetch_add(self.0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        RECORDING[1].fetch_add(1, Ordering::Relaxed);
        RECORDING[2].fetch_add(self.1, Ordering::Relaxed);
    }
}

/// Textures named on one line at most.
const MOST: usize = 32;

/// For the frame line: the recording side's cost, and per texture its
/// copies recorded, landed, written and dropped, per frame.
pub(crate) fn line(frames: f64) {
    let frames = frames.max(1e-9);
    let [ns, lists, textures] = std::array::from_fn(|i| RECORDING[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut each: Vec<(usize, usize, [u64; STEPS])> = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.as_mut()
            .map(|seen| {
                seen.iter_mut()
                    .filter(|(_, s)| s.counts.iter().any(|&n| n != 0))
                    .map(|(&at, s)| (at, s.bytes, std::mem::take(&mut s.counts)))
                    .collect()
            })
            .unwrap_or_default()
    };
    if lists == 0.0 && each.is_empty() {
        return;
    }
    each.sort_unstable_by_key(|e| e.0);
    let named = each.len();
    let mut text = String::new();
    for (at, bytes, [recorded, landed, written, stale]) in each.into_iter().take(MOST) {
        use std::fmt::Write;
        let per = |n: u64| n as f64 / frames;
        let _ = write!(
            text,
            "; {at:#x} ({} KB) {:.1}/{:.1}/{:.1}",
            bytes >> 10,
            per(recorded),
            per(landed),
            per(written)
        );
        if stale != 0 {
            let _ = write!(text, " ({:.1} stale)", per(stale));
        }
    }
    tracing::info!(
        "textures copied back per frame: recording them at the lists' close {:.3} ms ({lists:.1} lists, {textures:.1} \
         textures); {named} textures, by address (recorded/landed/written a frame){text}",
        ns / 1e6,
    );
}
