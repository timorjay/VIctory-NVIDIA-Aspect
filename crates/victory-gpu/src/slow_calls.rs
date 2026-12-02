//! Diagnostics: what the title's slow list calls are, and what in them takes
//! the time.
//!
//! The frame's chain of waits runs through the title's recording threads
//! inside our list calls, and through long ones: the timeline's "a long list
//! call", 50 us or more (some 560 a frame, a few of 5 ms). Two lines say what
//! they are:
//!
//! - By method, in every diagnostics build: the list calls `crate::list`
//!   times anyway (its `with_state_quiet`: the time the timeline and the
//!   recording line count) that took 50 us or more, and 500 us or more, by
//!   the method the title called, with their time. No clock is read for it,
//!   and nothing is counted for a call under 50 us; the method is known by
//!   the closure the call ran (its type's name, a constant). With
//!   `VICTORY_RECORD_SAMPLED` one call in 16 is timed: the counts are then of
//!   those, not scaled.
//! - By part, with `VICTORY_SLOW_CALLS=1` (read once; off by default): every
//!   such call is timed on the time-stamp counter, and so are the parts of
//!   it that may take long (the list's lock, waiting for a pipeline, the
//!   bind and its parts: the early texture pass, the descriptor tables,
//!   memory by address, root views and the heap pass, the heaps and pipeline
//!   set). Their times are kept by the thread for the call under way, and
//!   counted only for a call that turned out slow. `=2` also times what is done per
//!   view (the views listed, views made, made readable: buffer refreshes,
//!   texture uploads, state moves): many more clock reads. The whole calls
//!   the list-call timing leaves out (closes, resets, barriers, copies,
//!   clears) are timed too, on a line of their own.
//!
//! Cost: by method, a compare a call. `VICTORY_SLOW_CALLS=1`: about ten reads
//! of the time-stamp counter a draw (some 10 ns each), a thread-local reset a
//! call; `=2`: two reads more for each view a draw reads, and for each buffer
//! range and state move. The calls measured are slower by that much.

#[cfg(feature = "diagnostics")]
use crate::striped::Striped;
#[cfg(feature = "diagnostics")]
use std::cell::Cell;

/// The title's list methods, as the counts here group them.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Method {
    Draw,
    Indexed,
    Dispatch,
    Mesh,
    Indirect,
    Barrier,
    Copy,
    Clear,
    Pipeline,
    Roots,
    Tables,
    State,
    Close,
    Reset,
    Other,
}

#[cfg(feature = "diagnostics")]
const METHODS: usize = Method::Other as usize + 1;

#[cfg(feature = "diagnostics")]
const METHOD_NAMES: [&str; METHODS] = [
    "draws",
    "indexed draws",
    "dispatches",
    "mesh dispatches",
    "indirect executions",
    "barriers and syncs",
    "copies",
    "clears",
    "pipelines set",
    "root constants and views",
    "tables and heaps set",
    "other state",
    "closes",
    "resets",
    "others",
];

/// The method of the list call whose closure is named `name` (its type's
/// name: `victory_gpu::list::state::draw::{{closure}}`).
#[cfg(feature = "diagnostics")]
fn method_of(name: &str) -> Method {
    let function = name.rsplit("::").find(|part| !part.starts_with('{')).unwrap_or("");
    match function {
        "draw" => Method::Draw,
        "draw_indexed" => Method::Indexed,
        "dispatch" | "dispatch_x" => Method::Dispatch,
        "dispatch_mesh" | "dispatch_mesh_x" => Method::Mesh,
        "execute_indirect" => Method::Indirect,
        "barrier" | "barrier_groups" | "sync" => Method::Barrier,
        "buffer_copy" | "copy_memory" | "resolve" => Method::Copy,
        f if f.starts_with("copy_") => Method::Copy,
        "clear_rtv" | "clear_dsv" => Method::Clear,
        "set_pipeline" => Method::Pipeline,
        "compute_constant" | "graphics_constant" | "compute_constants" | "graphics_constants" | "compute_view"
        | "graphics_view" => Method::Roots,
        "compute_table" | "graphics_table" | "heaps" => Method::Tables,
        "index_buffer" | "vertex_buffers" | "targets" | "topology" | "viewports" | "scissors" | "blend_factor"
        | "stencil_ref" | "depth_bounds" | "sample_mask_x" => Method::State,
        "close" => Method::Close,
        "reset" | "reset_x" => Method::Reset,
        _ => Method::Other,
    }
}

/// The parts of a list call timed with `VICTORY_SLOW_CALLS`. They nest: the
/// bind holds the early texture pass, the tables, memory by address, root
/// views and the heaps and pipeline set; root views hold the heap pass; both
/// texture passes hold the heap's textures; the tables hold the views listed
/// and made and most of what is made readable; made readable holds buffer
/// refreshes, texture uploads and state moves (which come outside it too). A
/// bind that binds again (a texture detiled on the card) is counted twice.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Part {
    /// Waiting for the title list's draw state (its lock).
    Lock,
    /// Waiting for a host pipeline being made (`crate::pipeline` `ready`).
    Pipeline,
    /// `State::bind`, all of it.
    Bind,
    /// The texture pass a frame's first draw runs (`State::early_textures`).
    EarlyTextures,
    /// The heap pass of a shader that picks buffers by index, once a frame
    /// (`State::heap_buffers`).
    HeapBuffers,
    /// The textures of the heap picked by index (`State::heap_textures`).
    HeapTextures,
    /// The descriptor tables of a stage (`State::tables`).
    Tables,
    /// Title memory by address (`State::memory_ready`).
    Memory,
    /// Root constant buffer, shader resource and unordered access views.
    RootViews,
    /// The view heaps, root signature and host pipeline set on the list.
    SetPipeline,
    /// A table's slot made from the views this thread made in the recording
    /// (`HostHeap::make_listed`). Per view.
    Listed,
    /// A view made by the driver (`make_twinned`). Per view.
    MakeView,
    /// A view made readable (`readable`). Per view.
    Readable,
    /// A buffer range brought up to date at submission (`Shadow::refresh`).
    Refresh,
    /// A texture uploaded (`crate::texture::upload_from`).
    Upload,
    /// A texture's host copy moved to the state a use needs
    /// (`crate::list::ensure_state_as`).
    States,
}

#[cfg(feature = "diagnostics")]
const PARTS: usize = Part::States as usize + 1;

#[cfg(feature = "diagnostics")]
impl Part {
    /// Whether it comes once per view or range: timed only with
    /// `VICTORY_SLOW_CALLS=2`.
    const fn deep(self) -> bool {
        matches!(self, Part::Listed | Part::MakeView | Part::Readable | Part::Refresh | Part::Upload | Part::States)
    }
}

/// A part of a list call, timed from [`part`] until it is dropped.
pub(crate) struct Timed {
    /// When it began on the time-stamp counter (0: not timed).
    #[cfg(feature = "diagnostics")]
    began: u64,
    #[cfg(feature = "diagnostics")]
    part: Part,
}

/// Times `part` until what comes back is dropped (with `VICTORY_SLOW_CALLS`;
/// else, and in a build without diagnostics, nothing).
#[inline(always)]
pub(crate) fn part(part: Part) -> Timed {
    #[cfg(feature = "diagnostics")]
    {
        let wanted = if part.deep() { 2 } else { 1 };
        Timed {
            began: if level() >= wanted { tsc().max(1) } else { 0 },
            part,
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = part;
        Timed {}
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    #[inline(always)]
    fn drop(&mut self) {
        if self.began != 0 {
            spent(self.part, self.began);
        }
    }
}

/// A whole list call of the methods the list-call timing leaves out, timed
/// from [`whole`] until it is dropped.
pub(crate) struct Whole {
    #[cfg(feature = "diagnostics")]
    began: u64,
    #[cfg(feature = "diagnostics")]
    method: Method,
}

/// Times a whole call of `method` until what comes back is dropped (with
/// `VICTORY_SLOW_CALLS`; else nothing).
#[inline(always)]
pub(crate) fn whole(method: Method) -> Whole {
    #[cfg(feature = "diagnostics")]
    {
        Whole {
            began: if level() >= 1 { tsc().max(1) } else { 0 },
            method,
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = method;
        Whole {}
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Whole {
    #[inline(always)]
    fn drop(&mut self) {
        if self.began != 0 {
            let ticks = tsc().saturating_sub(self.began);
            if ticks >= slow_ticks() {
                note(&WHOLE[self.method as usize], ns(ticks));
            }
        }
    }
}

/// A descriptor table was made afresh in dynamic slots (counted for the
/// call under way, with `VICTORY_SLOW_CALLS`).
#[inline(always)]
pub(crate) fn fresh_table() {
    #[cfg(feature = "diagnostics")]
    if level() >= 1 {
        NOW.with(|n| n.fresh.set(n.fresh.get() + 1));
    }
}

/// `VICTORY_SLOW_CALLS`: 0 (off, the default), 1 (the parts), 2 (and those
/// per view). Read once.
#[cfg(feature = "diagnostics")]
fn level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = std::env::var("VICTORY_SLOW_CALLS")
            .ok()
            .and_then(|v| v.trim().parse::<u8>().ok())
            .unwrap_or(0)
            .min(2);
        if level > 0 {
            tracing::info!(
                switch = level,
                ticks_per_us = per_us(),
                "list calls are timed with their parts, counted for those of 50 us or more (VICTORY_SLOW_CALLS)"
            );
        }
        level
    })
}

/// The time-stamp counter.
#[cfg(feature = "diagnostics")]
#[inline(always)]
fn tsc() -> u64 {
    // SAFETY: a plain read of the time-stamp counter.
    unsafe { std::arch::x86_64::_rdtsc() }
}

/// Ticks of [`tsc`] a microsecond, measured once against the clock (a 2 ms
/// spin).
#[cfg(feature = "diagnostics")]
fn per_us() -> u64 {
    static PER_US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PER_US.get_or_init(|| {
        let (began, from) = (std::time::Instant::now(), tsc());
        while began.elapsed() < std::time::Duration::from_millis(2) {
            std::hint::spin_loop();
        }
        let ns = began.elapsed().as_nanos().max(1);
        ((u128::from(tsc().saturating_sub(from)) * 1000 / ns) as u64).max(1)
    })
}

/// Nanoseconds of `ticks` of [`tsc`].
#[cfg(feature = "diagnostics")]
fn ns(ticks: u64) -> u64 {
    (u128::from(ticks) * 1000 / u128::from(per_us())) as u64
}

/// Ticks of [`tsc`] in [`SLOW_NS`].
#[cfg(feature = "diagnostics")]
fn slow_ticks() -> u64 {
    per_us() * (SLOW_NS / 1000)
}

/// A slow call (the timeline's "a long list call"), and a very slow one.
#[cfg(feature = "diagnostics")]
const SLOW_NS: u64 = 50_000;
#[cfg(feature = "diagnostics")]
const VERY_SLOW_NS: u64 = 500_000;

/// What the call under way on this thread spent in each part (ticks, times
/// it ran), the tables it made afresh, and the parts touched since the call
/// began (a bit each).
#[cfg(feature = "diagnostics")]
struct Now {
    ticks: [Cell<u64>; PARTS],
    times: [Cell<u32>; PARTS],
    fresh: Cell<u32>,
    touched: Cell<u32>,
}

#[cfg(feature = "diagnostics")]
thread_local! {
    static NOW: Now = const {
        Now {
            ticks: [const { Cell::new(0) }; PARTS],
            times: [const { Cell::new(0) }; PARTS],
            fresh: Cell::new(0),
            touched: Cell::new(0),
        }
    };
}

#[cfg(feature = "diagnostics")]
fn spent(part: Part, began: u64) {
    let ticks = tsc().saturating_sub(began);
    let i = part as usize;
    NOW.with(|n| {
        n.ticks[i].set(n.ticks[i].get() + ticks);
        n.times[i].set(n.times[i].get() + 1);
        n.touched.set(n.touched.get() | (1 << i));
    });
}

/// A list call begins on this thread (`crate::list`'s `with_state_quiet`):
/// with `VICTORY_SLOW_CALLS`, when, and its parts start from nothing.
#[cfg(feature = "diagnostics")]
#[inline]
pub(crate) fn begins() -> Option<u64> {
    if level() == 0 {
        return None;
    }
    NOW.with(|n| {
        let mut touched = n.touched.replace(0);
        while touched != 0 {
            let i = touched.trailing_zeros() as usize;
            n.ticks[i].set(0);
            n.times[i].set(0);
            touched &= touched - 1;
        }
        n.fresh.set(0);
    });
    Some(tsc())
}

/// By method: calls of 50 us or more and their nanoseconds, then those of
/// 500 us or more and theirs.
#[cfg(feature = "diagnostics")]
static CALLS: [[Striped; 4]; METHODS] = [const { [const { Striped::new() }; 4] }; METHODS];
/// The same of the whole calls [`whole`] times.
#[cfg(feature = "diagnostics")]
static WHOLE: [[Striped; 4]; METHODS] = [const { [const { Striped::new() }; 4] }; METHODS];
/// Of the slow calls timed with their parts, by part: nanoseconds, times it
/// ran, calls it ran in.
#[cfg(feature = "diagnostics")]
static PART_NS: [Striped; PARTS] = [const { Striped::new() }; PARTS];
#[cfg(feature = "diagnostics")]
static PART_TIMES: [Striped; PARTS] = [const { Striped::new() }; PARTS];
#[cfg(feature = "diagnostics")]
static PART_CALLS: [Striped; PARTS] = [const { Striped::new() }; PARTS];
/// Slow calls timed with their parts, their nanoseconds, the tables they
/// made afresh.
#[cfg(feature = "diagnostics")]
static PARTED: [Striped; 3] = [const { Striped::new() }; 3];
/// Of those, by the largest of their parts that do not nest ([`LARGEST_NAMES`]).
#[cfg(feature = "diagnostics")]
static LARGEST: [Striped; LARGEST_PARTS] = [const { Striped::new() }; LARGEST_PARTS];

#[cfg(feature = "diagnostics")]
const LARGEST_PARTS: usize = 9;
#[cfg(feature = "diagnostics")]
const LARGEST_NAMES: [&str; LARGEST_PARTS] = [
    "the lock",
    "a pipeline",
    "the early texture pass",
    "tables",
    "memory by address",
    "root views",
    "the heaps and pipeline set",
    "the rest of the bind",
    "outside the bind",
];

#[cfg(feature = "diagnostics")]
fn note(counts: &[Striped; 4], ns: u64) {
    counts[0].add(1);
    counts[1].add(ns);
    if ns >= VERY_SLOW_NS {
        counts[2].add(1);
        counts[3].add(ns);
    }
}

/// The list call that began at `began` ([`begins`]; with
/// `VICTORY_SLOW_CALLS`) and took `took` (if `crate::copystat` timed it)
/// has returned; `F` is the closure it ran.
#[cfg(feature = "diagnostics")]
#[inline]
pub(crate) fn ended<F>(took: Option<std::time::Duration>, began: Option<u64>) {
    let ns_taken = match began {
        Some(began) => {
            let ticks = tsc().saturating_sub(began);
            if ticks < slow_ticks() {
                return;
            }
            ns(ticks)
        }
        None => match took {
            Some(took) if took.as_nanos() as u64 >= SLOW_NS => took.as_nanos() as u64,
            _ => return,
        },
    };
    let method = method_of(std::any::type_name::<F>());
    note(&CALLS[method as usize], ns_taken);
    if began.is_some() {
        parts(ns_taken);
    }
}

/// Counts the parts of the slow call that took `total` nanoseconds.
#[cfg(feature = "diagnostics")]
fn parts(total: u64) {
    let mut spent = [0u64; PARTS];
    NOW.with(|n| {
        let mut touched = n.touched.get();
        while touched != 0 {
            let i = touched.trailing_zeros() as usize;
            touched &= touched - 1;
            spent[i] = ns(n.ticks[i].get());
            PART_NS[i].add(spent[i]);
            PART_TIMES[i].add(u64::from(n.times[i].get()));
            PART_CALLS[i].add(1);
        }
        PARTED[2].add(u64::from(n.fresh.get()));
    });
    PARTED[0].add(1);
    PARTED[1].add(total);
    let at = |p: Part| spent[p as usize];
    let inner = [Part::EarlyTextures, Part::Tables, Part::Memory, Part::RootViews, Part::SetPipeline];
    let bind_rest = inner.iter().fold(at(Part::Bind), |left, &p| left.saturating_sub(at(p)));
    let outside = total.saturating_sub(at(Part::Lock) + at(Part::Pipeline) + at(Part::Bind));
    let shares = [
        at(Part::Lock),
        at(Part::Pipeline),
        at(Part::EarlyTextures),
        at(Part::Tables),
        at(Part::Memory),
        at(Part::RootViews),
        at(Part::SetPipeline),
        bind_rest,
        outside,
    ];
    let largest = (0..LARGEST_PARTS).max_by_key(|&i| shares[i]).unwrap_or(LARGEST_PARTS - 1);
    LARGEST[largest].add(1);
}

/// The calls of `counts` per frame, for a line: `"{name} {n} in {ms} ms
/// ({n} of 500 us or more in {ms} ms)"`, those with any.
#[cfg(feature = "diagnostics")]
fn by_method(counts: &[[Striped; 4]; METHODS], frames: f64) -> (String, [f64; 4]) {
    let mut text = Vec::new();
    let mut all = [0.0; 4];
    for (name, c) in METHOD_NAMES.iter().zip(counts) {
        let [n, ns, very, very_ns] = c.each_ref().map(|s| s.take() as f64 / frames);
        if n == 0.0 {
            continue;
        }
        for (sum, v) in all.iter_mut().zip([n, ns, very, very_ns]) {
            *sum += v;
        }
        text.push(format!(
            "{name} {n:.1} in {:.2} ms ({very:.1} of 500 us or more in {:.2} ms)",
            ns / 1e6,
            very_ns / 1e6
        ));
    }
    (text.join(", "), all)
}

/// For the recording line (`crate::copystat::log`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let (methods, [n, ns, very, very_ns]) = by_method(&CALLS, frames);
    if n > 0.0 {
        static SAMPLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let sampled = level() == 0
            && *SAMPLED.get_or_init(|| std::env::var_os("VICTORY_RECORD_SAMPLED").is_some_and(|v| v != "0"));
        tracing::info!(
            "list calls of 50 us or more per frame, by method{}: {n:.1} in {:.2} ms ({very:.1} of 500 us or more in \
             {:.2} ms): {methods}",
            if sampled { " (of the calls timed, one in 16 with VICTORY_RECORD_SAMPLED; not scaled)" } else { "" },
            ns / 1e6,
            very_ns / 1e6,
        );
    }
    let level = level();
    if level == 0 {
        return;
    }
    let [calls, total, fresh] = PARTED.each_ref().map(|s| s.take() as f64 / frames);
    let ms = PART_NS.each_ref().map(|s| s.take() as f64 / 1e6 / frames);
    let times = PART_TIMES.each_ref().map(|s| s.take() as f64 / frames);
    let within = PART_CALLS.each_ref().map(|s| s.take() as f64 / frames);
    let largest = LARGEST.each_ref().map(|s| s.take() as f64 / frames);
    let p = |part: Part| {
        let i = part as usize;
        format!("{:.2} ms ({:.1} times in {:.1} calls)", ms[i], times[i], within[i])
    };
    let deep = if level >= 2 {
        format!(
            "; per view: views listed {}, views made by the driver {}, made readable {} (buffer refreshes {}, \
             texture uploads {}, state moves {}: these come outside it too)",
            p(Part::Listed),
            p(Part::MakeView),
            p(Part::Readable),
            p(Part::Refresh),
            p(Part::Upload),
            p(Part::States)
        )
    } else {
        String::new()
    };
    let largest: Vec<String> = LARGEST_NAMES
        .iter()
        .zip(largest)
        .filter(|(_, n)| *n > 0.0)
        .map(|(name, n)| format!("{name} {n:.1}"))
        .collect();
    tracing::info!(
        "inside the list calls of 50 us or more per frame (VICTORY_SLOW_CALLS={level}): {calls:.1} calls \
         {:.2} ms; the list's lock {}; waiting for a pipeline {}; the bind {}: the early texture pass {}, \
         tables {} ({fresh:.1} made afresh), memory by address {}, root views {} (the heap pass {}), the \
         heaps, root signature and pipeline set {}; the heap's textures (in either pass) {}{deep}; the \
         largest part of each: {}",
        total / 1e6,
        p(Part::Lock),
        p(Part::Pipeline),
        p(Part::Bind),
        p(Part::EarlyTextures),
        p(Part::Tables),
        p(Part::Memory),
        p(Part::RootViews),
        p(Part::HeapBuffers),
        p(Part::SetPipeline),
        p(Part::HeapTextures),
        largest.join(", ")
    );
    let (methods, [n, ns, very, very_ns]) = by_method(&WHOLE, frames);
    if n > 0.0 {
        tracing::info!(
            "whole list calls of 50 us or more per frame that the list-call timing leaves out in part \
             (VICTORY_SLOW_CALLS): {n:.1} in {:.2} ms ({very:.1} of 500 us or more in {:.2} ms): {methods}",
            ns / 1e6,
            very_ns / 1e6
        );
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::{Method, method_of};

    #[test]
    fn a_call_is_known_by_its_closure() {
        assert_eq!(method_of("victory_gpu::list::state::draw::{{closure}}"), Method::Draw);
        assert_eq!(method_of("victory_gpu::list::state::draw_indexed::{{closure}}"), Method::Indexed);
        assert_eq!(method_of("victory_gpu::list::execute_indirect::{{closure}}"), Method::Indirect);
        assert_eq!(method_of("victory_gpu::list::dispatch_x::{{closure}}"), Method::Dispatch);
        assert_eq!(method_of("victory_gpu::list::copy_memory::{{closure}}"), Method::Copy);
        assert_eq!(method_of("victory_gpu::list::reset::{{closure}}::{{closure}}"), Method::Reset);
        assert_eq!(method_of("victory_gpu::list::state::graphics_table::{{closure}}"), Method::Tables);
        assert_eq!(method_of("something"), Method::Other);
    }
}
