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
    /// The container's bytes, until its translation is made
    /// ([`Shader::translated`]): nothing else reads them after that unless
    /// [`keeps_containers`]. Packed while it waits untranslated
    /// ([`pack_waiting`]).
    container: Mutex<Option<Bytes>>,
    /// The container's size, for the log.
    size: usize,
    /// When it was made ([`crate::host::now_ms`]), and whether
    /// [`pack_waiting`] has tried it.
    #[cfg(windows)]
    made: u64,
    #[cfg(windows)]
    pack_tried: std::sync::atomic::AtomicBool,
    /// Whether it is a stage of the ray-tracing structure builder
    /// ([`of_builder`]), worked out before the container is let go.
    #[cfg(windows)]
    builder: OnceLock<bool>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// Boxed: most containers are never translated, and a translation
    /// inline was some 270 bytes of each.
    #[cfg(windows)]
    translated: OnceLock<Option<Box<Translated>>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// A container's bytes: as the title gave them, or packed (zlib) while the
/// shader waits untranslated.
enum Bytes {
    Plain(Vec<u8>),
    Packed(Box<[u8]>),
}

impl Bytes {
    /// The bytes kept.
    fn kept(&self) -> usize {
        match self {
            Bytes::Plain(v) => v.len(),
            Bytes::Packed(p) => p.len(),
        }
    }

    /// The container's own `len` bytes.
    fn plain(&self, len: usize) -> Option<std::borrow::Cow<'_, [u8]>> {
        match self {
            Bytes::Plain(v) => Some(std::borrow::Cow::Borrowed(v)),
            Bytes::Packed(p) => {
                let mut out = vec![0u8; len];
                let (done, rc) = zlib_rs::decompress_slice(&mut out, p, zlib_rs::InflateConfig::default());
                (rc == zlib_rs::ReturnCode::Ok && done.len() == len).then_some(std::borrow::Cow::Owned(out))
            }
        }
    }
}

/// `bytes` packed, if that saves a tenth or more; unpacked again and
/// compared before it is given, so that what is kept always gives the
/// same bytes back.
fn pack(bytes: &[u8]) -> Option<Box<[u8]>> {
    let mut out = vec![0u8; zlib_rs::compress_bound(bytes.len())];
    let (packed, rc) = zlib_rs::compress_slice(&mut out, bytes, zlib_rs::DeflateConfig::new(3));
    let n = packed.len();
    if rc != zlib_rs::ReturnCode::Ok || n >= bytes.len() / 10 * 9 {
        return None;
    }
    out.truncate(n);
    let mut back = vec![0u8; bytes.len()];
    let (again, rc) = zlib_rs::decompress_slice(&mut back, &out, zlib_rs::InflateConfig::default());
    (rc == zlib_rs::ReturnCode::Ok && again == bytes).then(|| out.into_boxed_slice())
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
    #[cfg(windows)]
    start_packing();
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
                container: Mutex::new(Some(Bytes::Plain(bytes.to_vec()))),
                size: bytes.len(),
                #[cfg(windows)]
                made: crate::host::now_ms(),
                #[cfg(windows)]
                pack_tried: std::sync::atomic::AtomicBool::new(false),
                #[cfg(windows)]
                builder: OnceLock::new(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    /// The host shader, but for its code, which is in `dxil`.
    pub(crate) host: victory_shader::emit::HostShader,
    /// The host shader's code ([`Translated::dxil`]): packed while no
    /// pipeline has asked for it in a minute ([`pack_waiting`]).
    dxil: Mutex<Dxil>,
    /// Its bytes.
    dxil_len: usize,
    /// When a pipeline last asked for it ([`crate::host::now_ms`]), and
    /// whether packing it was tried and saved too little (not tried again:
    /// its bytes do not change).
    dxil_used: std::sync::atomic::AtomicU64,
    dxil_unpackable: std::sync::atomic::AtomicBool,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

/// A translation's code: as made, or packed (zlib) while no pipeline asks
/// for it.
#[cfg(windows)]
enum Dxil {
    Plain(Arc<[u8]>),
    Packed(Box<[u8]>),
}

#[cfg(windows)]
impl Translated {
    /// The host shader's code, unpacked again if it was packed (and kept so).
    pub(crate) fn dxil(&self) -> Arc<[u8]> {
        use std::sync::atomic::Ordering::Relaxed;
        self.dxil_used.store(crate::host::now_ms(), Relaxed);
        let mut dxil = self.dxil.lock().unwrap_or_else(|e| e.into_inner());
        if let Dxil::Packed(packed) = &*dxil {
            let mut out = vec![0u8; self.dxil_len];
            let (done, rc) = zlib_rs::decompress_slice(&mut out, packed, zlib_rs::InflateConfig::default());
            // (Packed by us and checked: this is not expected. Kept packed,
            // and no code is given: the pipeline is refused, not made of
            // wrong bytes.)
            if rc != zlib_rs::ReturnCode::Ok || done.len() != self.dxil_len {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::error!(?rc, "a packed translation does not unpack"));
                return Arc::from(Vec::new());
            }
            let saved = (self.dxil_len - packed.len()) as u64;
            KEPT[3].fetch_add(saved, Relaxed);
            PACKED[2].fetch_sub(1, Relaxed);
            PACKED[3].fetch_sub(saved, Relaxed);
            *dxil = Dxil::Plain(out.into());
        }
        match &*dxil {
            Dxil::Plain(bytes) => bytes.clone(),
            Dxil::Packed(_) => unreachable!("unpacked above"),
        }
    }

    /// Packs its code if no pipeline asked for it in `ms` by `now` and none
    /// holds it now; the bytes that saved.
    fn pack_if_idle(&self, ms: u64, now: u64) -> u64 {
        use std::sync::atomic::Ordering::Relaxed;
        if self.dxil_unpackable.load(Relaxed) || now.saturating_sub(self.dxil_used.load(Relaxed)) < ms {
            return 0;
        }
        let plain = {
            let Ok(dxil) = self.dxil.try_lock() else { return 0 };
            match &*dxil {
                // (One a pipeline being made holds is left for next time.)
                Dxil::Plain(bytes) if Arc::strong_count(bytes) == 1 => bytes.clone(),
                _ => return 0,
            }
        };
        let Some(packed) = pack(&plain) else {
            self.dxil_unpackable.store(true, Relaxed);
            return 0;
        };
        let mut dxil = self.dxil.lock().unwrap_or_else(|e| e.into_inner());
        // Still idle and the same bytes (the copy above holds one count)?
        let same = matches!(&*dxil, Dxil::Plain(bytes) if Arc::ptr_eq(bytes, &plain) && Arc::strong_count(bytes) == 2);
        if !same || now.saturating_sub(self.dxil_used.load(Relaxed)) < ms {
            return 0;
        }
        let saved = (plain.len() - packed.len()) as u64;
        *dxil = Dxil::Packed(packed);
        // (Counted under the lock, as the unpacking counts it back.)
        KEPT[3].fetch_sub(saved, Relaxed);
        PACKED[2].fetch_add(1, Relaxed);
        PACKED[3].fetch_add(saved, Relaxed);
        saved
    }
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
                let Some(bytes) = container.as_ref().and_then(|c| c.plain(self.size)) else {
                    // (Only taken here, once the translation is made.)
                    tracing::warn!(stage = self.stage, hash = %self.hash, "shader container let go before its translation");
                    return None;
                };
                let bytes = &*bytes;
                let done = translate(bytes);
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), bytes);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &*t.dxil());
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.dxil_len as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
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
                if !keeps_containers() {
                    let gone = container.take();
                    if let Some(Bytes::Packed(p)) = &gone {
                        // What packing it saved is no more.
                        PACKED[0].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                        PACKED[1].fetch_sub((self.size - p.len()) as u64, std::sync::atomic::Ordering::Relaxed);
                    }
                    let kept = gone.map_or(0, |c| c.kept());
                    KEPT[0].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[1].fetch_sub(kept as u64, std::sync::atomic::Ordering::Relaxed);
                }
                done.ok().map(Box::new)
            })
            .as_deref()
    }
}

#[cfg(windows)]
impl Shader {
    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let bytes = self.container()?;
        let c = Container::parse(&bytes).ok()?;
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
            let Some(bytes) = self.container() else {
                return false;
            };
            let Ok(c) = Container::parse(&bytes) else {
                return false;
            };
            c.part(FourCC::DXIL)
                .and_then(|part| victory_shader::native_programs(part.data).ok())
                .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
        })
    }

    /// The container's bytes, while they are kept.
    pub(crate) fn container(&self) -> Option<Vec<u8>> {
        let container = self.container.lock().unwrap_or_else(|e| e.into_inner());
        container.as_ref()?.plain(self.size).map(std::borrow::Cow::into_owned)
    }
}

/// Containers packed while they waited untranslated, and the bytes that
/// saved; translations packed now, and the bytes that saves.
#[cfg(windows)]
pub(crate) static PACKED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Starts the thread that packs waiting containers ([`pack_waiting`]), once
/// (`VICTORY_SHADER_PACK=0`: not, containers stay as they were given).
#[cfg(windows)]
fn start_packing() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if std::env::var_os("VICTORY_SHADER_PACK").is_some_and(|v| v == "0") || keeps_containers() {
            return;
        }
        let _ = std::thread::Builder::new().name("victory-shader-pack".into()).spawn(|| {
            // SAFETY: a plain call on our own thread. Lowest, not background
            // mode: it takes the shader table's lock and the shaders' own,
            // which threads of the title's wait for, and Windows' locks pass
            // no priority on to their holder.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(10));
                pack_waiting();
            }
        });
    });
}

/// Packs the containers that waited a minute untranslated: the title creates
/// some 25,000 and about a fifth are ever translated, the others kept as
/// given for the run. Their bytes (console programs beside DXIL bitcode)
/// pack to well under what they are, losslessly; a translation unpacks its
/// container first (some microseconds), and its output is the same. Each
/// is copied out under its lock and packed without it; one that a
/// translation took meanwhile is left alone.
#[cfg(windows)]
fn pack_waiting() {
    const WAITED_MS: u64 = 60_000;
    use std::sync::atomic::Ordering::Relaxed;
    let now = crate::host::now_ms();
    let (waiting, translated): (Vec<Arc<Shader>>, Vec<Arc<Shader>>) = {
        // (Busy: the next pass.)
        let Ok(shaders) = SHADERS.try_lock() else { return };
        let Some(shaders) = shaders.as_ref() else { return };
        let waiting = shaders
            .values()
            .filter(|s| {
                !s.pack_tried.load(Relaxed) && s.translated.get().is_none() && now.saturating_sub(s.made) >= WAITED_MS
            })
            .cloned()
            .collect();
        let translated = shaders.values().filter(|s| s.translated.get().is_some_and(Option::is_some)).cloned().collect();
        (waiting, translated)
    };
    // Translations no pipeline asked for in a minute: their code packed too
    // (a pipeline made later unpacks it first, and makes the same).
    for shader in translated {
        if let Some(Some(t)) = shader.translated.get() {
            t.pack_if_idle(WAITED_MS, now);
        }
    }
    for shader in waiting {
        let plain = {
            // (Held by a translation now: looked at again next time.)
            let Ok(container) = shader.container.try_lock() else { continue };
            match container.as_ref() {
                Some(Bytes::Plain(v)) => v.clone(),
                _ => continue,
            }
        };
        // Tried once, packed or not.
        shader.pack_tried.store(true, Relaxed);
        let Some(packed) = pack(&plain) else {
            continue;
        };
        let mut container = shader.container.lock().unwrap_or_else(|e| e.into_inner());
        // Still waiting, as it was copied?
        if shader.translated.get().is_none() && matches!(container.as_ref(), Some(Bytes::Plain(v)) if v.len() == plain.len()) {
            let saved = (plain.len() - packed.len()) as u64;
            *container = Some(Bytes::Packed(packed));
            KEPT[1].fetch_sub(saved, Relaxed);
            PACKED[0].fetch_add(1, Relaxed);
            PACKED[1].fetch_add(saved, Relaxed);
        }
    }
}

/// Whether containers are kept after their translation, for what reads
/// them later: the pipeline book (`VICTORY_PIPELINE_BOOK=1`) and picked
/// writes (`VICTORY_PICKED_WRITES`).
#[cfg(windows)]
fn keeps_containers() -> bool {
    known::on() || crate::picked::on()
}

#[cfg(windows)]
fn translate(container: &[u8]) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = crate::shader_cache::host_shader(container)?;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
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
    let mut host = host;
    let dxil: Arc<[u8]> = std::mem::take(&mut host.dxil).into();
    Ok(Translated {
        host,
        dxil_len: dxil.len(),
        dxil: Mutex::new(Dxil::Plain(dxil)),
        dxil_used: std::sync::atomic::AtomicU64::new(crate::host::now_ms()),
        dxil_unpackable: std::sync::atomic::AtomicBool::new(false),
        threads,
        used,
        stores,
        stores_by_address,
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

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    if !*ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")) {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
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
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
    /// Which of `shaders` `VICTORY_SKIP_PIPELINES` names, if any: looked up
    /// at the first draw or dispatch, not at each ([`skipped_shader`]).
    #[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
    skipped: OnceLock<Option<usize>>,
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
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// LOCAL (fxceless a35c557393): as [`host_pipeline`], for a draw into views
/// of the formats `bound`: if one has another format than the pipeline
/// declares for its slot, the host pipeline made for the bound formats.
#[cfg(windows)]
pub(crate) fn host_pipeline_for<'a>(this: This, bound: &host::TargetFormats) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = &pipeline(this).host;
    if p.formats != *bound && host::formats_differ(&p.formats, bound) {
        return make::for_formats(p, bound);
    }
    make::ready(p)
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

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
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
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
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
    #[cfg(windows)]
    make::early(&host);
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
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        #[cfg(all(windows, any(feature = "diagnostics", feature = "harness")))]
        skipped: OnceLock::new(),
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

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
}

#[cfg(test)]
mod tests {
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
