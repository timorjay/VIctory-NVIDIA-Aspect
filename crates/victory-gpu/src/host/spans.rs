//! Diagnostics: how long the card itself works on our submissions, by its own
//! timestamps (`VICTORY_CARD_SPANS=1`). The clock of the frame line
//! (`card_clock_line`) counts from the call that sends a submission to the
//! moment a thread of ours wakes behind its last signal: the time the system
//! takes to hand a submission to the card and to report it done is in it, 40
//! times a frame. Here two lists made once, of nothing but a timestamp, stand
//! around each submission, and a third heads the call of the submission's
//! compare of copies in the card's memory (`CARD_COMPARE`, its own
//! `ExecuteCommandLists` after the title's lists), when it has one: what the
//! card spends on those compares, with its barriers, apart from the title's
//! work (a view of the 174 MB heap is compared whole, 147 MB, after 2-14
//! submissions a frame).
//!
//! Each submission is also counted by whose work it carries ([`from_queue`]):
//! the title's graphics queue, its compute queues, its copy queues, or ours
//! alone (a present's copy, an upload). Every queue of the title's goes to
//! the one drawing queue of ours, so the card runs the compute queues' work
//! between the graphics queue's, never beside it as the console does: the
//! compute queues' time on the card is what a compute queue of ours could
//! at most take off the frame.

use std::cell::Cell;
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Host;

/// Submissions stamped before the first stamps are read and used again.
const SPANS: usize = 512;

/// Stamps a submission: in front, ahead of its compare, behind.
const STAMPS: usize = 3;

/// Whose work a submission carries ([`from_queue`]): the title's graphics
/// queue, its compute queues, its copy queues, ours alone.
const CLASSES: usize = 4;
const OURS: u8 = 3;
const NAMES: [&str; CLASSES] = ["the title's graphics queue", "its compute queues", "its copy queues", "ours alone"];

thread_local! {
    /// The class of what this thread sends to the card now ([`from_queue`]).
    static FROM: Cell<u8> = const { Cell::new(OURS) };
}

/// While it lives, what this thread sends to the card is the work of a
/// title queue ([`from_queue`]); the class before it comes back when it is
/// dropped.
pub(crate) struct Sending(u8);

impl Drop for Sending {
    fn drop(&mut self) {
        FROM.with(|f| f.set(self.0));
    }
}

/// What this thread sends to the card until the guard is dropped is the
/// work of a title queue of `kind` (the queue description's list type: 0
/// graphics, 2 compute, 3 copy). Cheap enough to be made whether or not
/// stamps are asked for.
pub(crate) fn from_queue(kind: u32) -> Sending {
    let class = match kind {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    Sending(FROM.with(|f| f.replace(class)))
}

/// One class's submissions ([`CLASSES`]): how many, ticks the card worked on
/// them, ticks it stood idle right before them.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Class {
    count: u64,
    busy: u64,
    before: u64,
}

/// The stamps of one queue's submissions.
pub(super) struct Spans {
    _allocator: ID3D12CommandAllocator,
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    /// The mapped results, three a submission ([`STAMPS`]).
    data: usize,
    lists: Vec<ID3D12CommandList>,
    ticks_per_ms: f64,
    next: usize,
    sums: Sums,
    /// The class of the submission each pair of lists went with last.
    classes: Vec<u8>,
    /// What [`Spans::sums`] holds, by class.
    by: [Class; CLASSES],
}

// SAFETY: free-threaded objects and a mapping only read behind a lock.
unsafe impl Send for Spans {}

/// What the stamps read so far add up to.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Sums {
    /// Submissions, ticks the card worked on them, ticks between them.
    count: u64,
    busy: u64,
    between: u64,
    /// Ticks of the longest one, and the last one's end.
    longest: u64,
    last: u64,
    /// Of them, the compares after the lists: how many, the ticks from
    /// their stamp to the submission's end, the longest.
    compares: u64,
    comparing: u64,
    compare_longest: u64,
}

impl Sums {
    /// The submission that ended at `end` had its compare's call begin at
    /// `mid` (0: it had none, or the stamp was not written).
    fn add_compare(&mut self, mid: u64, end: u64) {
        if mid == 0 || end < mid {
            return;
        }
        self.compares += 1;
        self.comparing += end - mid;
        self.compare_longest = self.compare_longest.max(end - mid);
    }

    /// A submission that ran from `start` to `end` (card ticks), after those
    /// before it. The start's stamp may be of before the last one's end: the
    /// part before that end is the last one's. The ticks it was counted
    /// working and the idle ticks right before it, if it was counted.
    fn add(&mut self, start: u64, end: u64) -> Option<(u64, u64)> {
        if start == 0 || end < start {
            return None;
        }
        let start = start.max(self.last);
        let took = end.saturating_sub(start);
        let before = if self.last != 0 { start - self.last } else { 0 };
        self.between += before;
        self.count += 1;
        self.busy += took;
        self.longest = self.longest.max(took);
        self.last = end.max(self.last);
        Some((took, before))
    }
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_SPANS").is_some_and(|v| v == "1"))
}

static SPANS_MADE: Mutex<Option<Option<Spans>>> = Mutex::new(None);

impl Host {
    /// The lists that go in front of a submission about to be sent to the
    /// drawing queue, at the head of its compare's call, and behind it, if
    /// stamps are asked for. The second is left out by a submission without
    /// a compare.
    pub(super) fn span_lists(&self) -> Option<[ID3D12CommandList; STAMPS]> {
        if !on() {
            return None;
        }
        let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
        let spans = made
            .get_or_insert_with(|| {
                self.make_spans()
                    .inspect_err(|e| tracing::warn!(error = %e, "no stamps around submissions"))
                    .ok()
            })
            .as_mut()?;
        let i = spans.next;
        spans.next = (i + 1) % SPANS;
        // The stamps of the submission that had these lists, that many
        // submissions ago: long done.
        // SAFETY: inside the mapping; written by the card at whole words.
        let [start, mid, end] = unsafe {
            let at = (spans.data as *mut u64).add(STAMPS * i);
            let read: [u64; STAMPS] = std::array::from_fn(|k| at.add(k).read_volatile());
            for k in 0..STAMPS {
                at.add(k).write_volatile(0);
            }
            read
        };
        if let Some((took, before)) = spans.sums.add(start, end) {
            let class = &mut spans.by[usize::from(spans.classes[i]).min(CLASSES - 1)];
            class.count += 1;
            class.busy += took;
            class.before += before;
        }
        spans.sums.add_compare(mid, end);
        spans.classes[i] = FROM.with(Cell::get);
        Some(std::array::from_fn(|k| spans.lists[STAMPS * i + k].clone()))
    }

    fn make_spans(&self) -> windows::core::Result<Spans> {
        let device = &self.device;
        // SAFETY: plain object creation; lists of one allocator recorded one
        // after the other.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: (STAMPS * SPANS) as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = self.read_back_buffer(8 * (STAMPS * SPANS) as u64).ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            std::ptr::write_bytes(data.cast::<u8>(), 0, 8 * STAMPS * SPANS);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let mut lists = Vec::with_capacity(STAMPS * SPANS);
            for i in 0..(STAMPS * SPANS) as u32 {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i);
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i, 1, &back, u64::from(i) * 8);
                list.Close()?;
                lists.push(list.cast()?);
            }
            Ok(Spans {
                _allocator: allocator,
                _heap: heap,
                _back: back,
                data: data as usize,
                lists,
                ticks_per_ms: self.queue.GetTimestampFrequency()? as f64 / 1000.0,
                next: 0,
                sums: Sums::default(),
                classes: vec![OURS; SPANS],
                by: [Class::default(); CLASSES],
            })
        }
    }
}

/// The GPU timestamps the title was given since the last frame-rate line:
/// how many, how often a later one was 1 ms or more after the one before
/// (written with another submission), and where the first few lie.
static STAMPED: Mutex<(u64, u64, u64, Vec<usize>)> = Mutex::new((0, 0, 0, Vec::new()));

/// The title's GPU timestamp at `at` was given the value `now` (ticks of 10
/// ns).
pub(crate) fn stamped(at: usize, now: u64) {
    if !on() {
        return;
    }
    let mut s = STAMPED.lock().unwrap_or_else(|e| e.into_inner());
    s.0 += 1;
    s.1 += u64::from(now.saturating_sub(s.2) > 100_000);
    s.2 = now;
    if s.3.len() < 64 && !s.3.contains(&at) {
        s.3.push(at);
        tracing::info!(address = format_args!("{at:#x}"), now, "a GPU timestamp of the title");
    }
}

/// The viewports' sizes seen (each said once): whether the title draws its
/// scene at sizes of its choice.
pub(crate) fn viewport(width: u32, height: u32) {
    if !on() || width < 1024 || height < 576 {
        return;
    }
    static SEEN: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 200 && !seen.contains(&(width, height)) {
        seen.push((width, height));
        tracing::info!(width, height, "a viewport of the title");
    }
}

/// For the frame-rate line: what the stamps read since the last one say, per
/// frame (they are of some [`SPANS`] submissions ago).
pub(super) fn line(frames: f64) {
    {
        let mut s = STAMPED.lock().unwrap_or_else(|e| e.into_inner());
        if s.0 > 0 {
            tracing::info!(
                "GPU timestamps the title asked for per frame: {:.1}, in {:.1} groups written at one time",
                s.0 as f64 / frames,
                s.1 as f64 / frames
            );
        }
        (s.0, s.1) = (0, 0);
    }
    let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(spans)) = made.as_mut() else {
        return;
    };
    let last = spans.sums.last;
    let s = std::mem::replace(&mut spans.sums, Sums { last, ..Sums::default() });
    let by = std::mem::take(&mut spans.by);
    let ms = |ticks: u64| ticks as f64 / spans.ticks_per_ms / frames;
    let classes: Vec<String> = by
        .iter()
        .zip(NAMES)
        .map(|(c, name)| {
            format!(
                "{name} {:.1} submissions, {:.2} ms working, {:.2} ms idle before them",
                c.count as f64 / frames,
                ms(c.busy),
                ms(c.before)
            )
        })
        .collect();
    tracing::info!(
        "the card's own stamps per frame: {:.1} submissions, working {:.1} ms, idle between them {:.1} ms, the longest {:.1} ms; \
         of the working, our compares of copies in the card's memory after the lists {:.1} ms in {:.1} (the longest {:.2} ms); \
         by whose work (all on our one drawing queue): {}",
        s.count as f64 / frames,
        ms(s.busy),
        ms(s.between),
        s.longest as f64 / spans.ticks_per_ms,
        ms(s.comparing),
        s.compares as f64 / frames,
        s.compare_longest as f64 / spans.ticks_per_ms,
        classes.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::Sums;

    #[test]
    fn submissions_add_up_without_counting_anything_twice() {
        let mut s = Sums::default();
        assert_eq!(s.add(100, 150), Some((50, 0)));
        assert_eq!(s.add(140, 200), Some((50, 0))); // began before the last one ended
        assert_eq!(s.add(260, 270), Some((10, 60)));
        assert_eq!((s.count, s.busy, s.between, s.longest, s.last), (3, 110, 60, 50, 270));
        // Never written, or nonsense: nothing.
        assert_eq!(s.add(0, 0), None);
        assert_eq!(s.add(300, 290), None);
        assert_eq!(s.count, 3);
        // Whole inside the last one.
        assert_eq!(s.add(265, 268), Some((0, 0)));
        assert_eq!((s.count, s.busy, s.between), (4, 110, 60));
    }

    #[test]
    fn compares_count_from_their_stamp_to_the_end() {
        let mut s = Sums::default();
        s.add_compare(180, 200);
        s.add_compare(0, 270); // no compare in that submission
        s.add_compare(300, 290); // nonsense
        s.add_compare(400, 450);
        assert_eq!((s.compares, s.comparing, s.compare_longest), (2, 70, 50));
    }
}
