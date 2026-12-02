//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    /// Its whole BLAKE3, as the pipeline book keeps it (`known::note`): there
    /// it named each container by hashing a copy of it at every pipeline the
    /// title created with it.
    #[cfg(windows)]
    pub(crate) full: [u8; 32],
    /// The container's bytes, until its translation is made
    /// ([`Shader::translated`]): nothing else reads them after that unless
    /// [`keeps_containers`].
    container: Mutex<Option<Vec<u8>>>,
    /// The container's size, for the log.
    size: usize,
    /// Whether it is a stage of the ray-tracing structure builder
    /// ([`of_builder`]), worked out before the container is let go.
    #[cfg(windows)]
    builder: OnceLock<bool>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// A per-material ray-tracing resolve (`*:CS_RaytracingResolve`) whose
    /// pipelines are made without waiting ([`make::async_resolves`]): worked
    /// out at creation, before the container is let go, and only with the
    /// structure builder (always `false` without `VICTORY_BVH_BUILDER=1`).
    #[cfg(windows)]
    pub(crate) rt_resolve: bool,
    /// Boxed: most containers are never translated, and a translation
    /// inline was some 270 bytes of each.
    #[cfg(windows)]
    translated: OnceLock<Option<Box<Translated>>>,
    /// Part 3's P9: a pixel shader translated for draws under the console's
    /// sample mask, in this form ([`Shader::masked`]); `None` for the title's
    /// own. Its hash is the title shader's: what goes by the hash (skip lists,
    /// sampler scopes) takes it for that shader.
    #[cfg(windows)]
    pub(crate) mask: Option<victory_shader::emit::PixelMask>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)?;
        #[cfg(windows)]
        if self.mask.is_some() {
            write!(f, " masked")?;
        }
        Ok(())
    }
}

/// Whether the title's sample mask (`OMSetSampleMaskX`, newer lists' slot 142)
/// is followed: draws under a mask that leaves pixels out discard those
/// pixels (part 3's P9, `crate::list::sample_mask_x`). On unless
/// `VICTORY_SAMPLE_MASK=0`; read once. Off, the call is ignored as before and
/// every draw and translation is as before.
pub(crate) fn sample_mask_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| sample_mask_switch(std::env::var_os("VICTORY_SAMPLE_MASK").as_deref()))
}

/// [`sample_mask_on`]'s value for the variable's value. Pure, for testing.
fn sample_mask_switch(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. A container is let go once its
/// translation is made ([`Shader::translated`]); translations are kept.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                #[cfg(windows)]
                full: *full.as_bytes(),
                container: Mutex::new(Some(bytes.to_vec())),
                size: bytes.len(),
                #[cfg(windows)]
                builder: OnceLock::new(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                rt_resolve: stage == "compute" && make::async_resolves() && make::rt_resolve(bytes),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                mask: None,
            })
        })
        .clone()
}

/// Lets go of every shader [`SHADERS`] holds, with its translation, and of
/// the masked twins (kept by those shaders' addresses): for `victory warm`'s
/// own process once it has named its pipelines (`known::names`). It makes
/// none, and the translations it made are in the shader cache on disk, where
/// the processes that make the pipelines read them; held, they stayed in its
/// memory for the whole warm.
#[cfg(windows)]
pub(crate) fn forget_shaders() {
    let twins = TWINS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let table = SHADERS.lock().unwrap_or_else(|e| e.into_inner()).take();
    for kept in &KEPT {
        kept.store(0, std::sync::atomic::Ordering::Relaxed);
    }
    drop((twins, table));
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it can store anywhere a later command may read, textures
    /// included ([`writes_images`]; `crate::quiet_waits`).
    pub(crate) writes: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                // Worked out while the container is here: it goes below.
                self.of_builder();
                let mut container = self.container.lock().unwrap_or_else(|e| e.into_inner());
                let Some(bytes) = container.as_deref() else {
                    // (Only taken here, once the translation is made.)
                    tracing::warn!(stage = self.stage, hash = %self.hash, "shader container let go before its translation");
                    return None;
                };
                let done = translate(bytes, self.mask);
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    // (A masked twin's beside it: `<hash>.pixel.mask<row>`.)
                    let masked = match self.mask {
                        Some(m) => format!(".mask{}", m.position_row.map_or_else(String::new, |r| r.to_string())),
                        None => String::new(),
                    };
                    let stem = format!("{}.{}{masked}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), bytes);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        masked = self.mask.is_some(),
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Err(e) if self.mask.is_some() => tracing::warn!(
                        hash = %self.hash,
                        error = %e,
                        "a pixel shader does not translate for draws under a sample mask: those draws draw every pixel"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                // Translated or not (a failed translation is not tried
                // again), the container is read no more: let go, unless a
                // switch that reads it later is on. About a fifth of the
                // title's containers are ever translated; the others stay.
                // (A title's pixel shader keeps it while the sample mask is
                // followed: its masked twins are translated from it, on a
                // draw under a mask, [`Shader::masked`]. Part 3's P9.)
                let twins_later = self.stage == "pixel" && self.mask.is_none() && sample_mask_on();
                if !keeps_containers() && !twins_later {
                    *container = None;
                    KEPT[0].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[1].fetch_sub(self.size as u64, std::sync::atomic::Ordering::Relaxed);
                }
                done.ok().map(Box::new)
            })
            .as_deref()
    }
}

/// The masked twins of pixel shaders ([`Shader::masked`]), by the title
/// shader's address (shaders live as long as the process, [`SHADERS`]) and the
/// form.
#[cfg(windows)]
#[allow(clippy::type_complexity)]
static TWINS: Mutex<Option<HashMap<(usize, victory_shader::emit::PixelMask), Arc<Shader>>>> = Mutex::new(None);

#[cfg(windows)]
impl Shader {
    /// The translation if it is made, without making it.
    fn translation_made(&self) -> Option<&Translated> {
        self.translated.get()?.as_deref()
    }

    /// Part 3's P9: this pixel shader as translated for draws under the
    /// console's sample mask, in the form `mask`
    /// (`victory_shader::emit::with_pixel_mask`): another shader to pipelines
    /// and to the pipeline library, made once for each form, with a copy of
    /// the container that goes once it is translated. From
    /// trustno1-coder/VIctory-NVIDIA 0938dd9 and another fork
    /// (both GPL-3.0; another fork's twin keeps the title shader's hash, and has a
    /// form for each row the position is read from).
    pub(crate) fn masked(&self, mask: victory_shader::emit::PixelMask) -> Arc<Shader> {
        let mut twins = TWINS.lock().unwrap_or_else(|e| e.into_inner());
        twins
            .get_or_insert_with(HashMap::new)
            .entry((std::ptr::from_ref(self) as usize, mask))
            .or_insert_with(|| {
                let container = self.container();
                if let Some(bytes) = &container {
                    KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                Arc::new(Shader {
                    stage: self.stage,
                    hash: self.hash.clone(),
                    full: self.full,
                    size: container.as_ref().map_or(0, Vec::len),
                    container: Mutex::new(container),
                    builder: OnceLock::new(),
                    ambient: None,
                    rt_resolve: false,
                    translated: OnceLock::new(),
                    mask: Some(mask),
                })
            })
            .clone()
    }

    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let container = self.container.lock().unwrap_or_else(|e| e.into_inner());
        let c = Container::parse(container.as_deref()?).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }

    /// Whether it is a compute stage of the ray-tracing structure builder:
    /// a program with a spilled user-data table. Worked out once.
    fn of_builder(&self) -> bool {
        use victory_shader::{Container, FourCC};
        *self.builder.get_or_init(|| {
            if self.stage != "compute" {
                return false;
            }
            let container = self.container.lock().unwrap_or_else(|e| e.into_inner());
            let Some(Ok(c)) = container.as_deref().map(Container::parse) else {
                return false;
            };
            c.part(FourCC::DXIL)
                .and_then(|part| victory_shader::native_programs(part.data).ok())
                .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
        })
    }

    /// The container's bytes, while they are kept.
    pub(crate) fn container(&self) -> Option<Vec<u8>> {
        self.container.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Whether containers are kept after their translation, for what reads
/// them later: picked writes (`VICTORY_PICKED_WRITES`). The pipeline book
/// (`VICTORY_PIPELINE_BOOK=1`) kept them all too, but it reads a container
/// once, at the first pipeline the title creates with it, which is before any
/// pipeline with it is made and so before its translation (`known::note`).
#[cfg(windows)]
fn keeps_containers() -> bool {
    crate::picked::on()
}

#[cfg(windows)]
fn translate(container: &[u8], mask: Option<victory_shader::emit::PixelMask>) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = match mask {
        Some(mask) => crate::shader_cache::host_shader_masked(container, mask)?,
        None => crate::shader_cache::host_shader(container)?,
    };
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let writes = stores || programs.iter().any(writes_images);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    Ok(Translated {
        host,
        threads,
        used,
        stores,
        stores_by_address,
        writes,
        picks: Default::default(),
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    let [shader] = shaders else { return false };
    shader.of_builder()
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// Whether the structure builder may run at all (`VICTORY_BVH_BUILDER=1`,
/// read once; see [`Builder`]). What is done only for the builder (its
/// sizes read back, its resolves made without waiting) asks this, so that
/// without the switch nothing changes.
pub(crate) fn builder_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1"))
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    if !builder_allowed() {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return !no_draws();
    }
    if no_draws() {
        return false;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

/// Whether a console program can store to a texture (an image store or
/// atomic), or code that does not decode: with [`stores`], whether a draw
/// with it may write memory a later command reads (`crate::quiet_waits`).
/// (The global data share is not translated: `lower::ds` refuses it.)
#[cfg(windows)]
fn writes_images(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        i.encoding == Encoding::Mimg && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// Part 3's P9: the host pipeline with its pixel shader translated for the
    /// console's sample mask, made on the first draw under one
    /// ([`host_pipeline_masked`]); `None` without a pixel shader.
    #[cfg(windows)]
    masked: OnceLock<Option<Arc<make::Pending>>>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
    /// Which of `shaders` `VICTORY_SKIP_PIPELINES` names, if any: looked up
    /// at the first draw or dispatch, not at each ([`skipped_shader`]).
    #[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
    skipped: OnceLock<Option<usize>>,
    /// Its draws and dispatches dropped as skipped, counted without a lock
    /// with `VICTORY_DROPS_QUICK` ([`note_drop`]): shared by the pipelines of
    /// the same skipped shader ([`SKIP_COUNTS`]).
    #[cfg(all(windows, feature = "diagnostics"))]
    skip_count: OnceLock<Arc<std::sync::atomic::AtomicU64>>,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    // (read first: a swap writes the line every recording thread reads, at
    // every bind)
    if p.bound.load(std::sync::atomic::Ordering::Relaxed) || p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.size, hash = %shader.hash, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() || no_draws() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Whether one of the containers of the title pipeline `this` is one `f`
/// picks (false for none bound). Known at the call, before any host
/// pipeline is made.
#[cfg(windows)]
pub(crate) fn shaders_any(this: This, f: impl Fn(&Shader) -> bool) -> bool {
    !this.is_null() && pipeline(this).shaders.iter().any(|s| f(s))
}

/// Whether a draw or dispatch with the title pipeline `this` can store to
/// memory through its shaders ([`Translated::writes`]; `crate::quiet_waits`),
/// asked without translating or making anything: `None` while one of its
/// shaders is not translated (or does not translate), and for none bound.
/// The host pipelines made of them (the bound formats', the masked twin)
/// run the same code.
#[cfg(windows)]
pub(crate) fn shaders_write(this: This) -> Option<bool> {
    if this.is_null() {
        return None;
    }
    let mut writes = false;
    for shader in &pipeline(this).shaders {
        writes |= shader.translation_made()?.writes;
    }
    Some(writes)
}

/// Diagnostics: whether nothing of the title's is drawn or dispatched
/// (`VICTORY_NO_DRAWS=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs). No host pipeline is given out, made or
/// started early, so no shader is translated and every draw and dispatch is
/// dropped as one whose pipeline is not made yet; everything else (the
/// title's code and streaming, our copies, uploads, clears and sends) runs
/// as before. The picture is black. The frame time then is the title's own
/// code and the work of ours that is not drawing: the floor no work on the
/// card's side can go below.
///
/// After stellarr-studio/kelvaroq patch 0061 (`VICTORY_NO_DRAWS`, after the
/// switch of the same name in another fork, GPL-3.0, which measured 42-53
/// ms a frame so): with nothing drawn, Kelvaroq's title held a locked 30 fps
/// in its heaviest prologue scene. Only in a diagnostics build: a play build
/// never asks, and says once that the variable is ignored there
/// ([`no_draws_ignored`]).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn no_draws() -> bool {
    let on = crate::asked!("VICTORY_NO_DRAWS");
    if on {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "VICTORY_NO_DRAWS: nothing of the title is drawn or dispatched (no host pipelines, no shaders translated; \
                 the picture is black): a diagnostics build's measure of the frame time without drawing, not for play"
            );
        });
    }
    on
}

#[cfg(all(windows, not(feature = "diagnostics")))]
#[inline(always)]
pub(crate) const fn no_draws() -> bool {
    false
}

/// In a play build, says once that `VICTORY_NO_DRAWS` is ignored there
/// ([`no_draws`]), at the first pipeline the title makes.
#[cfg(all(windows, not(feature = "diagnostics")))]
fn no_draws_ignored() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        if crate::switch::on("VICTORY_NO_DRAWS") {
            tracing::warn!("VICTORY_NO_DRAWS is ignored: it draws nothing only in a diagnostics build; everything is drawn");
        }
    });
}

/// LOCAL (fxceless a35c557393): as [`host_pipeline`], for a draw into views
/// of the formats `bound`: if one has another format than the pipeline
/// declares for its slot, the host pipeline made for the bound formats.
#[cfg(windows)]
pub(crate) fn host_pipeline_for<'a>(this: This, bound: &host::TargetFormats) -> Option<&'a host::HostPipeline> {
    if this.is_null() || no_draws() {
        return None;
    }
    let p = &pipeline(this).host;
    if p.formats != *bound && host::formats_differ(&p.formats, bound) {
        return make::for_formats(p, bound);
    }
    make::ready(p)
}

/// Part 3's P9: the host pipeline of a title pipeline for a draw under the
/// console's sample mask into views of the formats `bound` (as
/// [`host_pipeline_for`]): its pixel shader discards the pixels the mask leaves
/// out (`victory_shader::emit::with_pixel_mask`). `None` while it is being made
/// (its first use starts that, and the draw does not wait), when the title's
/// pipeline has no pixel shader, or when it cannot be made; the draw then
/// takes the title's pipeline, which draws every pixel. Asked once the title's
/// pipeline is made: the masked pixel shader reads the position where the
/// vertex or mesh shader writes it, which that translation says.
///
/// From trustno1-coder/VIctory-NVIDIA 0938dd9, with another fork's corrections (the position's row; the twin follows the bound
/// formats as the title's pipeline does). Both GPL-3.0.
#[cfg(windows)]
pub(crate) fn host_pipeline_masked<'a>(this: This, bound: &host::TargetFormats) -> Option<&'a host::HostPipeline> {
    if this.is_null() || no_draws() {
        return None;
    }
    let p = pipeline(this);
    let masked = match p.masked.get() {
        Some(masked) => masked.as_ref()?,
        None => {
            let ps = p.shaders.iter().position(|s| s.stage == "pixel");
            let before = p.shaders.iter().find(|s| matches!(s.stage, "vertex" | "mesh"));
            // (Not translated yet: left for a later draw.)
            let position_row = match (ps, before) {
                (Some(_), Some(before)) => victory_shader::emit::position_row(&before.translation_made()?.host.dxil),
                _ => None,
            };
            p.masked
                .get_or_init(|| {
                    let ps = ps?;
                    let mut shaders = p.shaders.clone();
                    shaders[ps] = shaders[ps].masked(victory_shader::emit::PixelMask { position_row });
                    let graphics = p.host.graphics.as_deref().map(|g| Box::new(g.clone()));
                    Some(Arc::new(make::Pending::new(shaders, graphics)))
                })
                .as_ref()?
        }
    };
    make::masked_for(masked, bound)
}

/// Whether the title's pipeline `this` has a pixel shader (diagnostics: a draw
/// under a sample mask without one draws, and writes depth, for every pixel;
/// `crate::draw` `mask_reset`).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn has_pixel_shader(this: This) -> bool {
    !this.is_null() && pipeline(this).shaders.iter().any(|s| s.stage == "pixel")
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    // The launcher's ray-tracing list names 1,034 shaders, and this is asked
    // at every draw and dispatch: the answer is kept with the pipeline, and
    // the one lookup is in a set rather than along the list.
    static HASHES: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    let at = *p.skipped.get_or_init(|| {
        let hashes = HASHES.get_or_init(|| {
            let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
            parse_skip_hashes(&value).into_iter().collect()
        });
        if hashes.is_empty() {
            return None;
        }
        p.shaders.iter().position(|shader| hashes.contains(&shader.hash))
    });
    at.map(|i| p.shaders[i].hash.as_str())
}

#[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Diagnostics: whether the drops of skipped shaders and of the structure
/// builder's stages are counted without a lock or a text made for each
/// (`VICTORY_DROPS_QUICK=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs). The launcher's ray-tracing list drops
/// 355 to 947 calls a frame (the player's session of 1 Dec, its saved
/// frames) and the builder 255 more, all from the title's recording
/// threads: each made its reason's text and took the one lock of
/// [`DROPS`]. With it each adds to a counter of its own and [`take_drops`]
/// gives the same reasons and counts. The frame's listing (`capture`) is
/// as before.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn drops_quick() -> bool {
    crate::asked!("VICTORY_DROPS_QUICK")
}

/// The counters of skipped shaders' drops ([`drops_quick`]), by hash.
#[cfg(all(windows, feature = "diagnostics"))]
static SKIP_COUNTS: Mutex<Option<HashMap<String, Arc<std::sync::atomic::AtomicU64>>>> = Mutex::new(None);

/// The reason the structure builder's dropped stages are counted under.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) const BUILDER_OFF: &str = "a stage of the ray-tracing structure builder, which is off";

/// The structure builder's stages dropped while it is off, counted with
/// [`drops_quick`] ([`note_builder_off`]).
#[cfg(all(windows, feature = "diagnostics"))]
static BUILDER_OFF_DROPS: crate::striped::Striped = crate::striped::Striped::new();

/// Counts a stage of the structure builder dropped while it is off.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_builder_off() {
    if drops_quick() {
        crate::capture::op(0, || format!("DROPPED {BUILDER_OFF}"));
        BUILDER_OFF_DROPS.add(1);
    } else {
        note_why(BUILDER_OFF.to_owned());
    }
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    // (Every draw is dropped: counted, not told why one by one.)
    if no_draws() {
        return;
    }
    if !this.is_null() && drops_quick() {
        let p = pipeline(this);
        if let Some(hash) = skipped_shader(p) {
            crate::capture::op(0, || format!("DROPPED skipped shader {hash}"));
            let count = p.skip_count.get_or_init(|| {
                let mut counts = SKIP_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
                counts.get_or_insert_with(HashMap::new).entry(hash.to_owned()).or_default().clone()
            });
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
    }
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    // Those counted without the lock ([`drops_quick`]), under the same
    // reasons.
    let builder_off = BUILDER_OFF_DROPS.take();
    if builder_off > 0 {
        *drops.entry(BUILDER_OFF.to_owned()).or_default() += builder_off;
    }
    if let Some(counts) = SKIP_COUNTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        for (hash, count) in counts {
            let n = count.swap(0, std::sync::atomic::Ordering::Relaxed);
            if n > 0 {
                *drops.entry(format!("skipped shader {hash}")).or_default() += n;
            }
        }
    }
    let mut drops: Vec<(String, u64)> = drops.into_iter().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    // (Nothing made ahead while nothing is drawn, `VICTORY_NO_DRAWS`.)
    #[cfg(windows)]
    if !no_draws() {
        make::early(&host);
    }
    #[cfg(all(windows, not(feature = "diagnostics")))]
    no_draws_ignored();
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        masked: OnceLock::new(),
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        #[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
        skipped: OnceLock::new(),
        #[cfg(all(windows, feature = "diagnostics"))]
        skip_count: OnceLock::new(),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8, which the
            // stream does not promise to be aligned.
            let code = unsafe { desc.stream.add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(copy(stage, &code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod samplers;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;
/// Device method 0x218's pipelines, from the title's own containers.
pub(crate) mod precompiled;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a
/// title's run: a library grown past `VICTORY_LIBRARY_KEEP_MB` is rebuilt
/// with the pipelines the run used first, `library::finish`).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::finish();
}

#[cfg(test)]
mod tests {
    /// `VICTORY_SAMPLE_MASK` (part 3's P9): on unless `0`.
    #[test]
    fn the_sample_mask_is_followed_unless_switched_off() {
        assert!(super::sample_mask_switch(None));
        for on in ["1", "", "yes"] {
            assert!(super::sample_mask_switch(Some(std::ffi::OsStr::new(on))), "{on:?}");
        }
        assert!(!super::sample_mask_switch(Some(std::ffi::OsStr::new("0"))));
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    /// The slice a title's stream (or a pre-build's) is in need not be
    /// 8-aligned: its bytecode is read as it lies.
    #[test]
    fn a_stream_of_any_alignment_is_read() {
        let vs = [1u8, 2, 3];
        let mut backing = [0u64; 5];
        // SAFETY: the 40 bytes of `backing`, one off its (aligned) start.
        let stream = unsafe { std::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>().add(1), 32) };
        stream[..4].copy_from_slice(&1u32.to_le_bytes()); // vertex shader
        stream[8..16].copy_from_slice(&(vs.as_ptr() as usize).to_le_bytes());
        stream[16..24].copy_from_slice(&vs.len().to_le_bytes());
        assert_ne!(stream.as_ptr() as usize % 8, 0);
        let desc = StreamDesc {
            size: 24,
            stream: stream.as_ptr(),
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut out),
            S_OK
        );
        assert_eq!(shaders(out), vec![("vertex", vs.to_vec())]);
        crate::object::release_boxed::<Pipeline>(out);
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container().unwrap_or_default()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}
