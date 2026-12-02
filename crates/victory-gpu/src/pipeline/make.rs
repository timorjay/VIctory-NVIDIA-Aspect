//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title
//! runs only once and whose pipeline takes longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline, TargetFormats};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    /// Shared by every pending pipeline with the same state ([`shared`]).
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    /// Boxed: of the title's tens of thousands of pipelines a few thousand
    /// are ever made, and a host pipeline inline was some 130 bytes of each.
    made: OnceLock<Option<Box<HostPipeline>>>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]).
    screen: bool,
    /// LOCAL: how long draws have waited for it so far, in microseconds
    /// ([`wait_once`]).
    waited_us: AtomicU64,
    /// LOCAL (fxceless a35c557393): the formats its state declares (zeros
    /// without a graphics state), and the same shaders and state for other
    /// formats bound at a draw ([`for_formats`]): a chain, one link per set.
    pub(crate) formats: TargetFormats,
    variant: OnceLock<Arc<Pending>>,
    /// The worker making it, as its index + 1 (0: none), and how many draws
    /// wait for it now ([`boost`]).
    maker: AtomicUsize,
    waiters: AtomicU32,
    /// A per-material ray-tracing resolve ([`async_resolves`]): while it is
    /// being made its dispatches are dropped at once, never waited for, and
    /// it is made on at most [`resolve_limit`] workers.
    no_wait: bool,
    /// Its place in the order the title created its pipelines (`usize::MAX`:
    /// none, or not kept), and whether it was started for a neighbour's first
    /// use ([`prefetch`]).
    seq: AtomicUsize,
    prefetched: AtomicBool,
}

/// Whether per-material ray-tracing resolves (`*:CS_RaytracingResolve`) are
/// made in the background without a draw waiting for them: only with the
/// structure builder (`VICTORY_BVH_BUILDER=1`,
/// [`super::builder_allowed`]); `VICTORY_RT_ASYNC_RESOLVE=0` turns it off
/// then. Read once.
///
/// Why: there are about a thousand of these programs, and the card's driver
/// takes seconds for one. In fxceless/victory-fork's run 403 (ray tracing
/// on), for the 3 minutes some were being made, the threads that record the
/// title's lists slept the frame's wait budget on them and dropped the
/// dispatch anyway: 279 ms a frame (20 readings) against 54 ms (5 readings)
/// once none was being made, at the same 3,000-4,000 draws.
///
/// Source: nightmarecatt/VIctory-NVIDIA c2a12b23, adapted from
/// fxceless/victory-fork 52dfd12e (there opt-in with
/// `VICTORY_RT_ASYNC_RESOLVE=1` besides the builder; here on with the
/// builder, which is itself opt-in).
pub(super) fn async_resolves() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::builder_allowed() && std::env::var_os("VICTORY_RT_ASYNC_RESOLVE").is_none_or(|v| v != "0"))
}

/// Whether a compute container is a per-material ray-tracing resolve: its
/// bytes name `CS_RaytracingResolve` (as fxceless/victory-fork 52dfd12e
/// finds them). Asked only with [`async_resolves`].
pub(super) fn rt_resolve(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RaytracingResolve";
    container.windows(NAME.len()).any(|w| w == NAME)
}

/// Dispatches dropped because their resolve was still being made
/// ([`Pending::no_wait`]), since the start.
static NOT_WAITED: AtomicU64 = AtomicU64::new(0);

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}

/// A graphics state in [`STATES`], held there weakly.
struct Kept(std::sync::Weak<GraphicsState>);

// SAFETY: as for [`Pending`]: a shared state is only read once made, and
// its input elements point into its own names, which move with it.
unsafe impl Send for Kept {}

/// The graphics states of the pending pipelines, by the BLAKE3 of their
/// description ([`GraphicsState::describe`], which names every field).
/// The title creates some 84,000 pipelines from a few thousand states, and
/// each held its own copy (some 600 bytes, and its input names): now
/// pipelines with the same state share one.
static STATES: Mutex<Option<std::collections::HashMap<[u8; 32], Kept>>> = Mutex::new(None);

/// The state of `graphics` (whose description is `described`) shared with
/// the pending pipelines that have the same one.
fn shared(graphics: Box<GraphicsState>, described: &str) -> Arc<GraphicsState> {
    let id = *blake3::hash(described.as_bytes()).as_bytes();
    let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let states = states.get_or_insert_with(Default::default);
    if let Some(kept) = states.get(&id).and_then(|k| k.0.upgrade()) {
        return kept;
    }
    // Those no pipeline holds any more go when the table has doubled since.
    static PRUNED_AT: AtomicUsize = AtomicUsize::new(1024);
    if states.len() >= PRUNED_AT.load(Ordering::Relaxed) {
        states.retain(|_, k| k.0.strong_count() > 0);
        PRUNED_AT.store((states.len() * 2).max(1024), Ordering::Relaxed);
    }
    let graphics: Arc<GraphicsState> = Arc::from(graphics);
    states.insert(id, Kept(Arc::downgrade(&graphics)));
    graphics
}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
            // A masked twin (`Shader::masked`, part 3's P9) has the title
            // shader's hash: its form tells them apart (the plain key stays as
            // it was).
            if let Some(mask) = s.mask {
                key.update(b"masked");
                key.update(&mask.position_row.map_or(u64::MAX, u64::from).to_le_bytes());
            }
        }
        let described = graphics.as_ref().map(|g| g.describe()).unwrap_or_default();
        key.update(described.as_bytes());
        let graphics = graphics.map(|g| shared(g, &described));
        // (`Shader::rt_resolve` is false without the builder.)
        let no_wait = graphics.is_none() && shaders.iter().any(|s| s.rt_resolve);
        Pending {
            no_wait,
            formats: graphics.as_ref().map_or([0; 9], |g| g.formats()),
            variant: OnceLock::new(),
            screen: graphics.as_ref().is_some_and(|g| g.screen_pass()),
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
            waited_us: AtomicU64::new(0),
            maker: AtomicUsize::new(0),
            waiters: AtomicU32::new(0),
            seq: AtomicUsize::new(usize::MAX),
            prefetched: AtomicBool::new(false),
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(&self) {
        self.make_with(|| {
            let began = Instant::now();
            let _ = super::library::take_driver_ms();
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            let whole = began.elapsed().as_millis() as u64;
            // The driver's part where it was reached ([`super::library::slow_by_driver`]).
            let ms = if super::library::slow_by_driver() {
                super::library::take_driver_ms().unwrap_or(whole)
            } else {
                whole
            };
            super::library::note_time(&self.key, ms);
            made
        });
    }

    fn make_with(&self, build: impl FnOnce() -> Option<HostPipeline>) {
        self.made.get_or_init(|| match catch_unwind(AssertUnwindSafe(build)) {
            Ok(pipeline) => pipeline.map(Box::new),
            Err(_) => {
                tracing::warn!(key = self.key, shaders = ?self.shaders, "host pipeline build panicked");
                None
            }
        });
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Pipelines made again for the formats bound at a draw, since the start.
static VARIANTS: AtomicU64 = AtomicU64::new(0);

/// Whether a draw into views of other formats than its pipeline declares
/// gets a host pipeline for those formats ([`for_formats`]); on unless
/// `VICTORY_TARGET_VARIANTS=0`.
fn variants_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TARGET_VARIANTS").is_none_or(|v| v != "0"))
}

/// The host pipeline for a draw with `p` into views of the formats `bound`
/// that `p` does not declare: that of the same shaders and state for those
/// formats, queued and waited for like the title's own.
#[cold]
pub(crate) fn for_formats<'a>(p: &'a Arc<Pending>, bound: &TargetFormats) -> Option<&'a HostPipeline> {
    match p.graphics.as_deref() {
        Some(g) if variants_on() => ready(variant(p, g, &super::host::formats_for(&p.formats, bound))),
        _ => ready(p),
    }
}

/// The pipeline of `p`'s shaders and state `g` for the formats `bound`:
/// found in the chain from `p`, or added to it (logged once per set).
fn variant<'a>(p: &'a Arc<Pending>, g: &GraphicsState, bound: &TargetFormats) -> &'a Arc<Pending> {
    let mut at = p;
    for _ in 0..64 {
        let next = at.variant.get_or_init(|| {
            let so_far = VARIANTS.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::info!(
                pipeline = %hashes(p),
                declared = ?p.formats,
                bound = ?bound,
                so_far,
                "a pipeline is made again for the render target formats bound at its draw (VICTORY_TARGET_VARIANTS=0: the draw goes out with the title's pipeline)"
            );
            Arc::new(Pending::new(p.shaders.clone(), Some(Box::new(g.with_formats(bound)))))
        });
        if next.formats == *bound {
            return next;
        }
        at = next;
    }
    p
}

/// Part 3's P9: the pipeline with a pixel shader for the console's sample mask
/// (`super::host_pipeline_masked`) for a draw into views of the formats
/// `bound`, picked as [`for_formats`] picks one; if it is not made, queued and
/// `None` at once ([`made_or_start`]). After another fork
/// (GPL-3.0).
pub(crate) fn masked_for<'a>(p: &'a Arc<Pending>, bound: &TargetFormats) -> Option<&'a HostPipeline> {
    match p.graphics.as_deref() {
        Some(g) if variants_on() && p.formats != *bound && super::host::formats_differ(&p.formats, bound) => {
            made_or_start(variant(p, g, &super::host::formats_for(&p.formats, bound)))
        }
        _ => made_or_start(p),
    }
}

/// The host pipeline if it is made; otherwise queued (on first use) and `None`
/// at once, for a draw that has another pipeline to go out with meanwhile.
/// Not noted for the next run's early start: no title pipeline has its key.
/// From trustno1-coder/VIctory-NVIDIA 0938dd9 (GPL-3.0).
fn made_or_start(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.made.get().is_none() {
        start(p, REQUESTED);
    }
    // (Made already where there are no workers: `start` made it here.)
    p.made.get()?.as_deref()
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    let first = !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed);
    if first {
        super::library::note_used(&p.key);
        if p.prefetched.load(Ordering::Relaxed) {
            PREFETCH[1].fetch_add(1, Ordering::Relaxed);
            if p.made.get().is_some() {
                PREFETCH[2].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if p.made.get().is_none() {
        // (Timed with `VICTORY_SLOW_CALLS`, for the list call under way.)
        let _waiting = crate::slow_calls::part(crate::slow_calls::Part::Pipeline);
        start(p, REQUESTED);
        if first {
            prefetch(p);
        }
        if p.no_wait {
            // Dropped at once while it is being made ([`async_resolves`]).
            let n = NOT_WAITED.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(
                    n,
                    being_made = WAITING.load(Ordering::Relaxed),
                    "ray-tracing resolves dropped while their pipeline is being made, not waited for (VICTORY_RT_ASYNC_RESOLVE=0: waited for)"
                );
            }
        } else {
            hurry(p);
            wait(p, crate::frame::current());
        }
    }
    p.made.get()?.as_deref()
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    created(p);
    if !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, EARLY);
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// LOCAL (the problem of fxceless issue #1181): whether one pipeline is
/// waited for at most one budget over the whole run, not one budget every
/// frame. A pipeline whose make takes longer than the budget (a driver
/// compile of tens of seconds, or one that never ends) otherwise cost the
/// whole budget in every frame in which a draw asked for it: with
/// `VICTORY_PIPELINE_WAIT_MS=10000` the picture stood still while the thing
/// drawn with it was in view, and moved again when the camera turned away.
/// After its budget its draws are dropped until it is made, as with any
/// pipeline past the frame's budget. On by default;
/// `VICTORY_PIPELINE_WAIT_ONCE=0` waits as before.
fn wait_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_ONCE").is_none_or(|v| v != "0"))
}

/// Whether a worker takes a pipeline a draw waits for now before the other
/// urgent ones (`VICTORY_PIPELINE_WAITED_FIRST=1`; off by default, flippable
/// in a run with `VICTORY_AB`).
///
/// A pipeline moves ahead when a draw is about to wait for it ([`hurry`]),
/// and the urgent ones were taken in that order. A wait ends after its budget
/// and the pipeline stays urgent: in a burst every frame added one, and each
/// new wait stood behind those no draw waited for any more. In the player's
/// ray-tracing part of 1 Dec 200 pipelines were queued at once (p90 8.4 s of
/// the driver's each, on 10 workers): 14 frames in a row waited their whole
/// 10 s, and a compute pipeline first bound at 19:08:03 was not made within
/// its 10 s and was translated at 19:09:09, a minute later.
fn waited_first() -> bool {
    crate::asked!("VICTORY_PIPELINE_WAITED_FIRST")
}

/// Urgent pipelines taken ahead of others for a draw waiting for them, since
/// the start ([`waited_first`]).
static WAITED_FIRST: AtomicU64 = AtomicU64::new(0);

/// Takes from `urgent` a pipeline a draw waits for now, unclaimed.
fn waited_now(urgent: &mut VecDeque<Arc<Pending>>) -> Option<Arc<Pending>> {
    let at = urgent.iter().position(|p| {
        p.queue_state.load(Ordering::Relaxed) == REQUESTED && p.waiters.load(Ordering::Relaxed) > 0
    })?;
    if at > 0 {
        WAITED_FIRST.fetch_add(1, Ordering::Relaxed);
    }
    urgent.remove(at)
}

/// How many of the title's pipelines created just before and just after one
/// are started when a draw first asks for it and it is not made
/// (`VICTORY_PIPELINE_PREFETCH=<n>`, at most 64; 0, the default: none). Read
/// once.
///
/// A pipeline no earlier run drew with is made when a draw first asks for it,
/// and a draw that waits holds up its recording thread, so the next new
/// pipeline of that thread is asked for only once this one is made: in the
/// player's session of 1 Dec (18:04:28-18:04:38, frame 8707) mesh pipelines
/// were made one after another, 2.0-2.4 s each, while nothing else was queued
/// (0 pipelines being made at 18:04:25, 26 at 18:04:39) and nine of the ten
/// workers had nothing to do; that frame waited 10 s. The title creates its
/// pipelines while it loads, likely a material's together (its passes:
/// depth, shadow, colour), so those created beside one a draw asks for may be
/// asked for soon. They are queued at the early start's priority, behind
/// every pipeline a draw asked for, and only while the queue is no longer
/// than the workers. Not shown yet: the counters (prefetched, of them asked
/// for later, and made by then) say whether the guess pays; one made and
/// never asked for costs a worker's time and its room in the library.
fn prefetch_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_PIPELINE_PREFETCH")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0)
            .min(64)
    })
}

/// The title's pipelines in the order it created them, held weakly
/// ([`prefetch`]); kept only with `VICTORY_PIPELINE_PREFETCH`.
static CREATED: Mutex<Vec<std::sync::Weak<Pending>>> = Mutex::new(Vec::new());

/// Since the start: pipelines started for a neighbour ([`prefetch`]), of them
/// asked for by a draw later, and made by then; first uses for which none
/// were started as the workers had enough to do.
static PREFETCH: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The title created `p`: its place in [`CREATED`].
fn created(p: &Arc<Pending>) {
    if prefetch_count() == 0 {
        return;
    }
    let mut all = CREATED.lock().unwrap_or_else(|e| e.into_inner());
    p.seq.store(all.len(), Ordering::Relaxed);
    all.push(Arc::downgrade(p));
}

/// A draw asked for `p` for the first time and it is not made: starts the
/// [`prefetch_count`] pipelines the title created on each side of it that are
/// not started yet.
fn prefetch(p: &Pending) {
    let n = prefetch_count();
    let seq = p.seq.load(Ordering::Relaxed);
    if n == 0 || seq == usize::MAX || !workers() {
        return;
    }
    if WAITING.load(Ordering::Relaxed) as usize > configured_workers() {
        PREFETCH[3].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let near: Vec<Arc<Pending>> = {
        let all = CREATED.lock().unwrap_or_else(|e| e.into_inner());
        (seq.saturating_sub(n)..=seq.saturating_add(n))
            .filter(|&at| at != seq)
            .filter_map(|at| all.get(at)?.upgrade())
            .collect()
    };
    for q in near {
        if q.shaders.is_empty()
            || q.no_wait
            || q.made.get().is_some()
            || q.used.load(Ordering::Relaxed)
            || q.queue_state.load(Ordering::Relaxed) != NOT_QUEUED
        {
            continue;
        }
        q.prefetched.store(true, Ordering::Relaxed);
        PREFETCH[0].fetch_add(1, Ordering::Relaxed);
        start(&q, EARLY);
    }
}

/// The frame's wait budget while the workers are behind
/// (`VICTORY_PIPELINE_BURST_WAIT_MS=<ms>`; unset, the default: never cut).
/// Read once.
///
/// With `VICTORY_PIPELINE_WAIT_MS=10000` (the launcher's) a frame may wait up
/// to 10 s for pipelines, so that what a pass draws once is not lost. When
/// more pipelines are asked for at once than the workers make in that time,
/// every frame waits all of it and the picture stands still until the queue
/// is done: the player's ray-tracing part of 1 Dec waited 10 s in 14 frames
/// in a row (19:07:09-19:09:07) and 5 more after (19:09:43-19:10:24), 190 of
/// its 205 s of waiting, while ~200 compute pipelines were made at about 1.4
/// a second. With this, after two frames in a row that waited their whole
/// budget with more pipelines queued than workers, the frame's budget is cut
/// to this many ms until the queue is no longer than the workers: the title
/// runs on, and the draws of pipelines not made yet are dropped meanwhile, as
/// past any budget (visible: what those draws would draw is missing until
/// its pipeline is made). Passes over the screen keep their own budget, and
/// each pipeline its own whole one ([`wait_once`]).
fn burst_wait() -> Option<Duration> {
    static MS: OnceLock<Option<u64>> = OnceLock::new();
    MS.get_or_init(|| {
        std::env::var("VICTORY_PIPELINE_BURST_WAIT_MS").ok().and_then(|v| v.trim().parse().ok())
    })
    .map(Duration::from_millis)
}

/// Frames in a row that waited their whole budget, whether the budget is cut
/// now ([`burst_wait`]), and the frames it was cut in since the start.
static EXHAUSTED_RUN: AtomicU32 = AtomicU32::new(0);
static BURST: AtomicBool = AtomicBool::new(false);
static BURST_FRAMES: AtomicU64 = AtomicU64::new(0);

/// At the first wait of a frame: whether the frame before it waited its whole
/// budget away (`exhausted`).
fn burst_note(exhausted: bool) {
    if burst_wait().is_none() {
        return;
    }
    if BURST.load(Ordering::Relaxed) {
        BURST_FRAMES.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if !exhausted {
        EXHAUSTED_RUN.store(0, Ordering::Relaxed);
        return;
    }
    if EXHAUSTED_RUN.fetch_add(1, Ordering::Relaxed) + 1 >= 2
        && WAITING.load(Ordering::Relaxed) as usize > configured_workers()
        && !BURST.swap(true, Ordering::Relaxed)
    {
        tracing::info!(
            being_made = WAITING.load(Ordering::Relaxed),
            ms = burst_wait().map_or(0, |d| d.as_millis() as u64),
            "pipelines: two frames in a row waited their whole budget with the workers behind; \
             the frame's budget is cut until they catch up (VICTORY_PIPELINE_BURST_WAIT_MS)"
        );
    }
}

/// Whether the frame's budget is cut now: until the queue is no longer than
/// the workers.
fn burst_now() -> bool {
    if !BURST.load(Ordering::Relaxed) {
        return false;
    }
    if WAITING.load(Ordering::Relaxed) as usize > configured_workers() {
        return true;
    }
    if BURST.swap(false, Ordering::Relaxed) {
        EXHAUSTED_RUN.store(0, Ordering::Relaxed);
        tracing::info!(
            being_made = WAITING.load(Ordering::Relaxed),
            frames = BURST_FRAMES.load(Ordering::Relaxed),
            "pipelines: the workers caught up; the frame's whole budget again"
        );
    }
    false
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    // The whole budget (a pipeline's own, [`wait_once`]), and the frame's: cut
    // while the workers are behind ([`burst_wait`]).
    let full = if screen { screen_budget() } else { wait_budget() };
    let budget = match burst_wait() {
        Some(cut) if !screen && burst_now() => full.min(cut),
        _ => full,
    };
    if budget.is_zero() {
        return;
    }
    // LOCAL: what is left of this pipeline's own budget ([`wait_once`]).
    let own = if wait_once() {
        let own = full.saturating_sub(Duration::from_micros(p.waited_us.load(Ordering::Relaxed)));
        if own.is_zero() {
            return;
        }
        own
    } else {
        Duration::MAX
    };
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            // Whether the frame before this one waited its whole budget away.
            if !screen && spent.0 != u64::MAX {
                burst_note(spent.1 >= full && spent.0 + 1 == frame);
            }
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1).min(own);
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    // The worker making it runs as the title's threads do while a draw
    // waits for it (list item X14).
    if p.waiters.fetch_add(1, Ordering::Relaxed) == 0 {
        boost(p, true);
    }
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    if p.waiters.fetch_sub(1, Ordering::Relaxed) == 1 && p.made.get().is_none() {
        boost(p, false);
    }
    let waited = started.elapsed().min(left);
    if waited >= Duration::from_millis(50) && async_resolves() {
        // Which pipeline a frame's wait went on, with the builder
        // (nightmarecatt/VIctory-NVIDIA c2a12b23 logs it in every run).
        static LONG: AtomicU64 = AtomicU64::new(0);
        static LONG_MS: AtomicU64 = AtomicU64::new(0);
        let ms = waited.as_millis() as u64;
        let all_ms = LONG_MS.fetch_add(ms, Ordering::Relaxed) + ms;
        let n = LONG.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(64) {
            tracing::info!(
                n,
                all_ms,
                ms,
                made = p.made.get().is_some(),
                being_made = WAITING.load(Ordering::Relaxed),
                shaders = ?p.shaders,
                "a host pipeline was waited for 50 ms or more"
            );
        }
    }
    if wait_once() && p.made.get().is_none() {
        let before = p.waited_us.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        if Duration::from_micros(before) + waited >= full {
            tracing::info!(
                shaders = ?p.shaders,
                ms = full.as_millis() as u64,
                "a pipeline not made within its wait: its draws are dropped until it is (VICTORY_PIPELINE_WAIT_ONCE=0: waited for every frame)"
            );
        }
    }
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

/// How many workers may make ray-tracing resolves at once
/// ([`Pending::no_wait`]): all but a quarter of them (at least one), which
/// stay free for the pipelines draws ask for. nightmarecatt/VIctory-NVIDIA
/// c2a12b23 (fxceless/victory-fork 52dfd12e).
fn resolve_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| resolve_limit_of(configured_workers()))
}

/// [`resolve_limit`] for `workers` workers.
fn resolve_limit_of(workers: usize) -> usize {
    workers.saturating_sub((workers / 4).max(1)).max(1)
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    /// Requested ones a draw is waiting for now ([`hurry`]): before the other
    /// requested ones. Each is in `requested` too; whichever place a worker
    /// takes it from first, the other finds it claimed.
    urgent: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
    /// Requested per-material ray-tracing resolves ([`Pending::no_wait`]),
    /// those started early, and how many are being made ([`resolve_limit`]).
    /// They are hundreds at once and take seconds each: in the one line of
    /// requested pipelines every other pipeline a draw asked for stood behind
    /// them (fxceless/victory-fork run 405: 300 ms frames with the resolves
    /// not waited for, 90 to 530 draws a frame dropped). Empty without the
    /// builder.
    resolves: VecDeque<Arc<Pending>>,
    early_resolves: VecDeque<Arc<Pending>>,
    resolves_now: usize,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            urgent: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
            resolves: VecDeque::new(),
            early_resolves: VecDeque::new(),
            resolves_now: 0,
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if p.no_wait {
            if priority == REQUESTED {
                self.resolves.push_back(p.clone());
            } else {
                self.early_resolves.push_back(p.clone());
            }
        } else if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            // (Requested ones are claimed once: one moved ahead is in both.)
            let requested = |list: &mut VecDeque<Arc<Pending>>| {
                std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)
            };
            // One a draw waits for now before those whose waits have ended
            // ([`waited_first`]).
            if waited_first() {
                p = waited_now(&mut self.urgent);
            }
            p = p.or_else(|| requested(&mut self.urgent)).or_else(|| requested(&mut self.requested));
            // Ray-tracing resolves after the requested ones, on so many
            // workers ([`resolve_limit`]); none without the builder.
            let resolves = self.resolves_now < resolve_limit();
            if p.is_none() && resolves {
                p = requested(&mut self.resolves);
            }
            if p.is_none() {
                p = unclaimed(&mut self.early);
            }
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
            if p.is_none() && resolves {
                p = unclaimed(&mut self.early_resolves);
            }
        }
        let p = p?;
        if p.no_wait {
            self.resolves_now += 1;
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

/// Moves `p`, which a draw is about to wait for, ahead of the other requested
/// pipelines if no worker has taken it yet (`VICTORY_PIPELINE_URGENT=0`: it
/// waits its turn, as before). Requested pipelines were made in the order
/// first asked for; at the world's first frames up to 1,400 were queued, and
/// a draw that waited for one waited behind all of them, its budget spent
/// and the draw dropped, while pipelines no draw waited for were made
/// (list review PL-3).
fn hurry(p: &Arc<Pending>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_URGENT").is_none_or(|v| v != "0")) {
        return;
    }
    if p.queue_state.load(Ordering::Relaxed) != REQUESTED || p.screen && screens_first() || !workers() {
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED && !queue.urgent.iter().any(|q| Arc::ptr_eq(q, p)) {
        queue.urgent.push_back(p.clone());
        HURRIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Pipelines moved ahead for a waiting draw, since the start.
static HURRIED: AtomicU64 = AtomicU64::new(0);

/// Each worker's thread handle (0: none yet), and whether a waiting draw
/// raised its priority ([`boost`]).
static WORKER_THREADS: [AtomicUsize; 64 + SCREEN_WORKERS] = [const { AtomicUsize::new(0) }; 64 + SCREEN_WORKERS];
static RAISED: [AtomicBool; 64 + SCREEN_WORKERS] = [const { AtomicBool::new(false) }; 64 + SCREEN_WORKERS];

/// Whether a worker making a pipeline a draw waits for is raised to normal
/// priority until no draw waits for it or it is made (list item X14, after
/// xcl's pso_async: Pending::want/unwant). The workers run at "lowest", below
/// the title's threads, so a draw waiting for one waited behind every busy
/// title thread as well (priority inversion): its budget ran out sooner and
/// the draw was dropped. `VICTORY_PIPELINE_BOOST=0`: never raised.
fn boost_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_BOOST").is_none_or(|v| v != "0"))
}

/// The priority a worker runs at when no draw waits for its pipeline.
fn base_priority(screens_only: bool) -> windows::Win32::System::Threading::THREAD_PRIORITY {
    use windows::Win32::System::Threading::*;
    // Below the title's own threads (loading, recording), and the streaming
    // one, which is below normal itself (`VICTORY_PIPELINE_LOWEST=0`: level
    // with it, as before).
    let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
    if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL }
}

/// Raises (`up`) or lowers again the worker making `p`, if one is.
fn boost(p: &Pending, up: bool) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::*;
    if !boost_on() {
        return;
    }
    let Some(i) = p.maker.load(Ordering::Relaxed).checked_sub(1) else {
        return;
    };
    let thread = WORKER_THREADS[i].load(Ordering::Relaxed);
    if thread == 0 {
        return;
    }
    RAISED[i].store(up, Ordering::Relaxed);
    let priority = if up { THREAD_PRIORITY_NORMAL } else { base_priority(i >= GENERAL_WORKERS.load(Ordering::Relaxed)) };
    // SAFETY: a thread handle of ours that is never closed.
    let _ = unsafe { SetThreadPriority(HANDLE(thread as *mut _), priority) };
    if up {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Workers raised for a waiting draw, since the start (logged with "host
/// pipelines all made").
static BOOSTS: AtomicU64 = AtomicU64::new(0);

/// The general workers' count once started (the rest take passes over the
/// screen alone).
static GENERAL_WORKERS: AtomicUsize = AtomicUsize::new(usize::MAX);

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit()) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// Before worker `i` takes a pipeline: while the system's commit headroom
/// (with what page files can still grow by, [`crate::pagefile::commit_left`])
/// is under 2 GiB and 512 MiB more for each worker before this one, it
/// waits. The driver's compiles take memory of their own, and a cold cache
/// queues hundreds at once: two workers alone took a PC without a page file
/// to its commit limit while loading (the research report on
/// trustno1-coder/VIctory-NVIDIA, its windows-memory.md; fxceless proposed
/// throttling them by commit headroom). Worker 0 never waits, so pipelines
/// are still made, one at a time. `VICTORY_PIPELINE_COMMIT_GATE=0`: never.
fn commit_gate(i: usize) {
    static ON: OnceLock<bool> = OnceLock::new();
    if i == 0 || !*ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_COMMIT_GATE").is_none_or(|v| v != "0")) {
        return;
    }
    const MIB: u64 = 1 << 20;
    let needed = 2048 * MIB + i as u64 * 512 * MIB;
    let mut said = false;
    while let Some((left, _)) = crate::pagefile::commit_left()
        && left < needed
    {
        static TIMES: AtomicU64 = AtomicU64::new(0);
        if !said && TIMES.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                worker = i,
                commit_left_mb = left >> 20,
                needed_mb = needed >> 20,
                "a pipeline worker waits: the system is near its commit limit"
            );
        }
        said = true;
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// The general workers' count ([`worker_count`] of `VICTORY_PIPELINE_WORKERS`
/// and the logical processors), worked out once.
fn configured_workers() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        worker_count(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
        )
    })
}

/// Starts the workers ([`configured_workers`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = configured_workers();
        tracing::info!(workers, "pipeline workers");
        GENERAL_WORKERS.store(workers, Ordering::Relaxed);
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        for i in 0..workers + screens {
            let screens_only = i >= workers;
            let spawned = std::thread::Builder::new()
                .name(format!("victory-pipelines-{i}"))
                .spawn(move || {
                    let base = base_priority(screens_only);
                    // SAFETY: plain calls on our own thread; the handle made
                    // for [`boost`] is kept open for the process's life.
                    unsafe {
                        use windows::Win32::Foundation::*;
                        use windows::Win32::System::Threading::*;
                        let _ = SetThreadPriority(GetCurrentThread(), base);
                        let mut own = HANDLE::default();
                        let process = GetCurrentProcess();
                        if i < WORKER_THREADS.len()
                            && DuplicateHandle(process, GetCurrentThread(), process, &mut own, 0, false, DUPLICATE_SAME_ACCESS)
                                .is_ok()
                        {
                            WORKER_THREADS[i].store(own.0 as usize, Ordering::Relaxed);
                        }
                    }
                    loop {
                        if !screens_only {
                            commit_gate(i);
                        }
                        let p = next(screens_only);
                        if i < WORKER_THREADS.len() {
                            p.maker.store(i + 1, Ordering::Relaxed);
                            // A draw may already wait for it.
                            if p.waiters.load(Ordering::Relaxed) > 0 {
                                boost(&p, true);
                            }
                        }
                        p.make();
                        p.maker.store(0, Ordering::Relaxed);
                        if i < RAISED.len() && RAISED[i].swap(false, Ordering::Relaxed) {
                            // SAFETY: a plain call on our own thread.
                            let _ = unsafe {
                                windows::Win32::System::Threading::SetThreadPriority(
                                    windows::Win32::System::Threading::GetCurrentThread(),
                                    base,
                                )
                            };
                        }
                        if p.no_wait || p.was_slow.load(Ordering::Relaxed) {
                            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            if p.no_wait {
                                queue.resolves_now -= 1;
                            } else {
                                queue.slow_now -= 1;
                            }
                            AVAILABLE.notify_all();
                        }
                        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                            drained();
                        } else {
                            super::library::save_while_busy();
                        }
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "no pipeline worker");
            } else {
                running = true;
            }
        }
        running
    })
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            raised_for_a_draw = BOOSTS.load(Ordering::Relaxed),
            moved_ahead_for_a_draw = HURRIED.load(Ordering::Relaxed),
            waited_first = WAITED_FIRST.load(Ordering::Relaxed),
            prefetched = PREFETCH[0].load(Ordering::Relaxed),
            prefetched_then_asked = PREFETCH[1].load(Ordering::Relaxed),
            prefetched_made_when_asked = PREFETCH[2].load(Ordering::Relaxed),
            prefetch_skipped_busy = PREFETCH[3].load(Ordering::Relaxed),
            burst_frames = BURST_FRAMES.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Part 3's P9: a pixel shader's masked twin (`Shader::masked`) keeps the
    /// title shader's hash, is one shader for each form, and gives its
    /// pipeline a key of its own for each row the position is read from; the
    /// plain pipeline's key is as before.
    #[test]
    fn a_masked_twin_has_a_pipeline_key_of_its_own() {
        use victory_shader::emit::PixelMask;
        let vs = super::super::shader("vertex", b"a vertex container of the masked twin test");
        let ps = super::super::shader("pixel", b"a pixel container of the masked twin test");
        let key = |shaders: Vec<Arc<Shader>>| Pending::new(shaders, None).key().to_owned();
        let plain = key(vec![vs.clone(), ps.clone()]);
        let mut seen = vec![plain.clone()];
        for position_row in [None, Some(0), Some(2)] {
            let twin = ps.masked(PixelMask { position_row });
            assert!(Arc::ptr_eq(&twin, &ps.masked(PixelMask { position_row })), "one twin a form");
            assert_eq!(twin.hash, ps.hash);
            assert_eq!(format!("{twin:?}"), format!("{ps:?} masked"));
            let k = key(vec![vs.clone(), twin]);
            assert!(!seen.contains(&k), "{position_row:?}: a key of its own");
            seen.push(k);
        }
        assert_eq!(key(vec![vs, ps]), plain);
    }

    #[test]
    fn a_panicking_pipeline_is_refused_and_the_worker_continues() {
        let failed = Arc::new(Pending::new(Vec::new(), None));
        let next = Arc::new(Pending::new(Vec::new(), None));
        let failed_job = failed.clone();
        let next_job = next.clone();

        std::thread::spawn(move || {
            failed_job.make_with(|| panic!("synthetic pipeline build panic"));
            next_job.make_with(|| None);
        })
        .join()
        .expect("the pipeline worker should survive");

        assert!(matches!(failed.made.get(), Some(None)));
        assert!(matches!(next.made.get(), Some(None)));
        failed.make_with(|| panic!("a completed pipeline should not be rebuilt"));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Ray-tracing resolves ([`Pending::no_wait`]) go after the requested
    /// pipelines, share one budget of workers ([`resolve_limit`]) whether
    /// requested or started early, and one promoted is claimed once
    /// (after nightmarecatt/VIctory-NVIDIA c2a12b23's test).
    #[test]
    fn rt_resolves_share_one_worker_budget_and_are_claimed_once() {
        let resolve = || {
            let mut p = Pending::new(Vec::new(), None);
            p.no_wait = true;
            Arc::new(p)
        };
        let (early, promoted) = (resolve(), resolve());
        let regular = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&promoted, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&promoted, REQUESTED, false), Some(false));
        assert_eq!(queue.push_as(&regular, REQUESTED, false), Some(true));

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &regular));
        assert_eq!(queue.resolves_now, 0);
        queue.resolves_now = resolve_limit();
        assert!(queue.pop(false, 1).is_none());
        queue.resolves_now = 0;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.resolves_now, 1);
        queue.resolves_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early));
        assert!(queue.pop(false, 1).is_none());
    }

    /// With `VICTORY_PIPELINE_WAITED_FIRST`, the urgent pipeline a draw waits
    /// for now is taken before one moved ahead earlier whose wait has ended;
    /// with none waited for, nothing is taken that way.
    #[test]
    fn a_pipeline_a_draw_waits_for_now_goes_first() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (stale, now) = (new(), new());
        let mut urgent = VecDeque::new();
        for p in [&stale, &now] {
            p.queue_state.store(REQUESTED, Ordering::Relaxed);
            urgent.push_back(p.clone());
        }
        now.waiters.store(1, Ordering::Relaxed);
        assert!(Arc::ptr_eq(&waited_now(&mut urgent).unwrap(), &now));
        assert!(waited_now(&mut urgent).is_none(), "no other draw waits");
        assert_eq!(urgent.len(), 1);
        assert!(Arc::ptr_eq(&urgent[0], &stale));
    }

    /// All but a quarter of the workers, at least one, make resolves.
    #[test]
    fn resolves_leave_a_quarter_of_the_workers() {
        assert_eq!(resolve_limit_of(1), 1);
        assert_eq!(resolve_limit_of(2), 1);
        assert_eq!(resolve_limit_of(4), 3);
        assert_eq!(resolve_limit_of(16), 12);
    }

    /// Without the structure builder no pipeline is a resolve made without
    /// waiting (the test runs without `VICTORY_BVH_BUILDER`).
    #[test]
    fn no_resolve_is_left_unwaited_without_the_builder() {
        if std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1") {
            return;
        }
        assert!(!async_resolves());
        assert!(!Pending::new(Vec::new(), None).no_wait);
        assert!(rt_resolve(b"..xx:CS_RaytracingResolve.."));
        assert!(!rt_resolve(b"CS_ScreenProbes_TemporalResolve"));
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }
}
