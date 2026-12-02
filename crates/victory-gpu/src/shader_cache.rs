//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `victory-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use victory_pipeline::{Cache, Converter};
use victory_shader::emit::{HostShader, PixelMask, StaticSampler, UserData};
use victory_shader::resource::RootIndexedView;
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds this process spent translating ([`host_shader`]'s misses).
static TRANSLATING_NS: AtomicU64 = AtomicU64::new(0);
/// Translations of [`SLOW_TRANSLATION_MS`] or more not yet taken ([`take_slow_translations`]).
static SLOW_TRANSLATIONS: std::sync::Mutex<Vec<(String, f64, u32)>> = std::sync::Mutex::new(Vec::new());
const SLOW_TRANSLATION_MS: f64 = 250.0;

/// Milliseconds this process has spent translating so far (cache misses only).
pub fn translating_ms() -> f64 {
    TRANSLATING_NS.load(Ordering::Relaxed) as f64 / 1e6
}

/// The translations of 250 ms or more since the last call: the program (16 hex digits, as logs
/// name it), milliseconds, and the forms tried (`victory_shader::emit::take_forms_tried`).
pub fn take_slow_translations() -> Vec<(String, f64, u32)> {
    std::mem::take(&mut *SLOW_TRANSLATIONS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    // The index of precompiled programs beside it (device method 0x218).
    crate::pipeline::precompiled::use_precompiled(dir.with_file_name("precompiled"));
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// For the frame-rate line (`split_line`): what became of the console's early depth test
/// (`VICTORY_EARLY_DEPTH`) in the pixel programs translated so far, when that changed.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(_frames: f64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let [given, off, exports, coverage, discards] = victory_shader::emit::early_depth_counts();
    let total = given + off + exports + coverage + discards;
    if total > 0 && LAST.swap(total, Ordering::Relaxed) != total {
        tracing::info!(
            given,
            off,
            exports,
            coverage,
            discards,
            "pixel programs translated so far whose console code tests depth before them: given the host's early test (VICTORY_EARLY_DEPTH, on by default), left with the late test (switch =0), left with it as they write depth or stencil, as they write their coverage (VICTORY_EARLY_DEPTH_COVERAGE_LATE), as they may discard and write no unordered views (VICTORY_EARLY_DEPTH_KILL_LATE)"
        );
    }
}

/// For the frame-rate line (`split_line`): what the translation's card-side switches
/// (`VICTORY_WATERFALL_SHAPE`, `VICTORY_DISJOINT_BARRIERS`, `VICTORY_WAVE_MEETINGS_LEAN`,
/// `VICTORY_WAVE64_PAIRED`, `VICTORY_LDS_LOOP_ATOMICS`, `VICTORY_LEAN_EXCHANGES`,
/// `VICTORY_LDS_ATOMIC_SUB_LOOP`, `VICTORY_PACKED_WORD_STORE`, `VICTORY_SHADOW_RAYS_OCCLUDED`)
/// did in the programs translated so far, when that changed. They are read once and keyed in the cache, so this is the line
/// that shows a run with one on translated with it (a cold or new key: what the cache serves
/// is not counted).
#[cfg(feature = "diagnostics")]
pub(crate) fn switches_line(_frames: f64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let counts = victory_shader::emit::switch_counts();
    let [shaped, disjoint, unordered, paired, looped, lean, answered, sub_loops, packed, occluded] =
        counts;
    let total: u64 = counts.iter().sum();
    if total > 0 && LAST.swap(total, Ordering::Relaxed) != total {
        tracing::info!(
            "card-side switches of the translation, in programs translated so far: {shaped} waterfall loops proven by their shape \
             (VICTORY_WATERFALL_SHAPE), {disjoint} meetings of host waves before LDS accesses left out as the writes cannot meet \
             (VICTORY_DISJOINT_BARRIERS), {unordered} as their order does not count (VICTORY_WAVE_MEETINGS_LEAN), {paired} wave64 \
             programs taken with two console lanes a host lane (VICTORY_WAVE64_PAIRED), {looped} made a fence alone before an LDS \
             atomic in a loop (VICTORY_LDS_LOOP_ATOMICS), {lean} meetings of the host waves' exchanges left out and {answered} \
             exchanges of their answers taken from an earlier one (VICTORY_LEAN_EXCHANGES), {sub_loops} atomic additions on \
             LDS of a negated value made compare-exchange loops (VICTORY_LDS_ATOMIC_SUB_LOOP), {packed} image stores of \
             one packed word stored as an integer (VICTORY_PACKED_WORD_STORE), {occluded} ray node tests of shadow programs \
             answered occluded (VICTORY_SHADOW_RAYS_OCCLUDED)"
        );
    }
}

/// What identifies a translation beside its container: the translator
/// (the BLAKE3 of its sources, `build.rs`), the settings it runs with, and
/// what it was told of the host. Not our executable: a rebuild of anything
/// else used to translate every shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = env!("VICTORY_TRANSLATOR").as_bytes().to_vec();
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `VICTORY_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "VICTORY_BVH_MISS",
            // LOCAL: colours and image stores with NaN made 0.
            "VICTORY_NAN_SCRUB",
            // LOCAL (fxceless #1216): constant buffer slots marked.
            "VICTORY_CONSTANT_MARKS",
            "VICTORY_WAVE_WIDE",
            "VICTORY_WAVE_DEEP_SKIPS",
            "VICTORY_WAVE_OWN_BITS",
            "VICTORY_WAVE_LOCAL",
            // edsuuu: a descriptor read by the lanes EXEC lets run it.
            "VICTORY_GUARDED_DESCRIPTORS",
            "VICTORY_F16_NEAREST",
            // regiumlepidi 854f57f (by hand): console threads from a group counter.
            "VICTORY_THREAD_TICKET",
            "VICTORY_HELPER_OWN",
            "VICTORY_FIRSTLANE_OWN",
            "VICTORY_FIRST_HALF",
            "VICTORY_STRICT_JOINS",
            "VICTORY_MESH_OUTPUT_STRICT",
            "VICTORY_BVH_FENCES",
            "VICTORY_BVH_BOUNDS",
            // nightmarecatt/VIctory-NVIDIA a40f280f (cgbj-fork 3a95566c): translations
            // made only for the structure builder (`victory_shader::emit::bvh_builder`),
            // and the builder's tail lanes masked.
            "VICTORY_BVH_BUILDER",
            "VICTORY_PARTIAL_LANES",
            // Neo 37b0ace: waterfall loops proven by their shape.
            "VICTORY_WATERFALL_SHAPE",
            // ToLIManl/VIctory-Hydra: LDS barriers between disjoint writes left out.
            "VICTORY_DISJOINT_BARRIERS",
            // trustno1-coder/VIctory-NVIDIA 41b4a056: pixel programs keep the console's early depth
            // test (on by default); trustno1-coder/VIctory-NVIDIA #2043 (NotADonky43): not those
            // that write their coverage; duckey-dev/VIctory-Duckey e762481474: nor those that may
            // discard and write no unordered views. (The rule as resolved is keyed below too.)
            "VICTORY_EARLY_DEPTH",
            "VICTORY_EARLY_DEPTH_COVERAGE_LATE",
            "VICTORY_EARLY_DEPTH_KILL_LATE",
            // trustno1-coder/VIctory-NVIDIA 89cfae29: no meetings where LDS order does not count.
            "VICTORY_WAVE_MEETINGS_LEAN",
            // stellarr-studio/kelvaroq 0041: mesh shaders declare the launch stage's payload.
            "VICTORY_MESH_LAUNCH",
            // stellarr-studio/kelvaroq patch 0052: refused wave64 programs with two console lanes a host lane.
            "VICTORY_WAVE64_PAIRED",
            // trustno1-coder/VIctory-NVIDIA #1880, #550: the constant table after the instructions.
            "VICTORY_CODE_TABLE_AFTER",
            // TaynanGT (fxceless cd935520): the water light's tile lists,
            // one slot a lane, on 32-lane hosts.
            "VICTORY_WATER_TILE_SLOTS",
            // foxhound 85b56b99 (part 4's P2): the water's tiled light.
            "VICTORY_WATER_ALL_WRITE",
            // another fork (part 3's P5): programs named for the paired form.
            "VICTORY_PAIRED_FOR",
            "VICTORY_WATER_LOCAL_PLAIN",
            // trustno1-coder/VIctory-NVIDIA 64d4931b (foxhound 9f8838b): LDS atomics in loops
            // get a fence, not a meeting of the host waves.
            "VICTORY_LDS_LOOP_ATOMICS",
            // readmet3xt-lab/foxhound 10d0d7c (Marvisak/VIctory #3619): atomic additions on
            // LDS of a negated value as compare-exchange loops, which NVIDIA's compiler takes.
            "VICTORY_LDS_ATOMIC_SUB_LOOP",
            // Saul5662: an image store of one packed word to all four channels stored as an
            // integer, bit for bit (R9G9B9E5 in R32_UINT; emit/packed.rs).
            "VICTORY_PACKED_WORD_STORE",
            // After Stas Darevskiy: shadow rays answered occluded while the structures are not
            // built (emit/intersect.rs).
            "VICTORY_SHADOW_RAYS_OCCLUDED",
            // The host waves' exchanges with one meeting, their answers exchanged once
            // (emit/exchange.rs; the one-meeting exchange named in trustno1-coder 89cfae29).
            "VICTORY_LEAN_EXCHANGES",
            // trustno1-coder/VIctory-NVIDIA 9eb44fa6: the face programs keep shared memory past
            // their header's size.
            "VICTORY_LDS_BOUNDS_EXEMPT",
            // trustno1-coder/VIctory-NVIDIA 6bbb6bca: mesh loops closed by a jump stop at the
            // limit through their own exit, not a `ret`.
            "VICTORY_MESH_LOOP_EXITS",
            // voidopcode/vilocity 767369a (another fork): image stores
            // keep their infinities under the NaN scrub.
            "VICTORY_NAN_SCRUB_STORE_INF",
            // tshadofr/Leila patches 0011 and 0013: colours held to the console's HDR range.
            "VICTORY_HDR_CLAMP",
            // tshadofr/Leila patch 0011: s_min/s_max set SCC when the first source wins.
            "VICTORY_SCALAR_MINMAX_SCC",
            // another fork (part 3's P11): shift-adds' SCC, saturating conversions, the
            // division fix-up's zeros.
            "VICTORY_LSHL_ADD_SCC",
            "VICTORY_CVT_SATURATE",
            "VICTORY_DIV_FIXUP_ZERO_FIRST",
            // tshadofr/Leila 0011 (part 3.5's L4): a null view's sizes as one texel and level.
            "VICTORY_NULL_VIEW_SIZE",
            // tshadofr/Leila 0011: the legacy multiply-add fused, as RDNA 2 runs it.
            "VICTORY_LEGACY_FMA",
            // (Not VICTORY_SAMPLE_MASK, part 3's P9: it says which draws ask for the masked
            // form of a pixel program, which has keys of its own (`mask_key`); no translation
            // changes with it.)
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // The early depth rule as the translator reads it: its switches are on unless set to 0,
        // so an unset name and one set to 1 give the same translations, and the defaults
        // changed (translations cached with the switch unset meant it off).
        bytes.push(victory_shader::emit::early_depth_rule());
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    // Constant buffers read through the heap as raw bytes (docs/bindless-cbv.md): only when on,
    // so that with it off every key is the one before.
    if victory_shader::emit::cbv_in_place() {
        hash.update(b"VICTORY_CBV_IN_PLACE=1");
    }
    *hash.finalize().as_bytes()
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    // Its compute programs go into the index of device method 0x218's
    // pipelines too (`crate::pipeline::precompiled`), translated or not.
    crate::pipeline::precompiled::record(container);
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    host_shader_as(container, None)
}

/// The translation of a pixel shader container for draws under the console's sample mask, in
/// the form `mask` (`victory_shader::emit::with_pixel_mask`), cached apart from its plain one
/// ([`mask_key`]). Part 3's P9 (trustno1-coder/VIctory-NVIDIA 0938dd9, another fork; both GPL-3.0).
pub(crate) fn host_shader_masked(container: &[u8], mask: PixelMask) -> Result<HostShader, String> {
    host_shader_as(container, Some(mask))
}

fn host_shader_as(container: &[u8], mask: Option<PixelMask>) -> Result<HostShader, String> {
    // (The translator is told which program it translates, as run logs name
    // it: settings that name programs, `VICTORY_LDS_BOUNDS_EXEMPT`.)
    // (Timed: [`translating_ms`], [`take_slow_translations`].)
    let translate = |c: &[u8]| {
        let digest = blake3::hash(c).to_hex();
        let began = std::time::Instant::now();
        let _ = victory_shader::emit::take_forms_tried();
        let run = || victory_shader::emit::translate(c);
        let done = victory_shader::emit::with_program(&digest[..16], || match mask {
            Some(mask) => victory_shader::emit::with_pixel_mask(mask, run),
            None => run(),
        });
        let ns = began.elapsed().as_nanos() as u64;
        TRANSLATING_NS.fetch_add(ns, Ordering::Relaxed);
        let forms = victory_shader::emit::take_forms_tried();
        let ms = ns as f64 / 1e6;
        if ms >= SLOW_TRANSLATION_MS {
            SLOW_TRANSLATIONS.lock().unwrap_or_else(|e| e.into_inner()).push((digest[..16].to_owned(), ms, forms));
        }
        done.map_err(|e| e.to_string())
    };
    let shader = match CACHE.get() {
        Some(cache) => cached(cache, &mask_key(build(), mask), container, translate),
        None => translate(container),
    }?;
    #[cfg(feature = "diagnostics")]
    let shader = paired_override(container, shader);
    Ok(shader)
}

/// The cache's key for a translation in the masked form `mask` ([`host_shader_masked`]):
/// `key` itself for the plain form (every entry made before stays good), else one of its own
/// for each row the position is read from, so that the masked and the plain translation of a
/// program never share an entry.
fn mask_key(key: [u8; 32], mask: Option<PixelMask>) -> [u8; 32] {
    let Some(mask) = mask else {
        return key;
    };
    let mut hash = blake3::Hasher::new();
    hash.update(&key);
    hash.update(b"pixel program under the console's sample mask");
    hash.update(&mask.position_row.map_or(u64::MAX, u64::from).to_le_bytes());
    *hash.finalize().as_bytes()
}

/// Try cache entries made by the paired-wave translator for the 32-lane,
/// one-million-descriptor host. The normal translation remains our source
/// of binding metadata and remains in the translation cache.
#[cfg(feature = "diagnostics")]
fn paired_override(container: &[u8], mut shader: HostShader) -> HostShader {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("VICTORY_PAIRED_SHADER_DIR").map(PathBuf::from)) else {
        return shader;
    };
    // (Nor with VICTORY_CBV_IN_PLACE: those programs read constant buffers as such.)
    if shader.stage != HwStage::Cs
        || victory_shader::emit::host_settings() != [32, 999_999, 0, 0]
        || victory_shader::emit::cbv_in_place()
    {
        return shader;
    }
    let digest = blake3::hash(container).to_hex();
    let hash = &digest[..16];
    let path = dir.join(format!("{hash}.vsh"));
    let mut bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return shader,
        Err(e) => {
            tracing::warn!(hash, error = %e, "could not read paired shader");
            return shader;
        }
    };
    // Paired VSH1 entries predate the half-view list. These programs have
    // none. The equality check includes the list on our side.
    bytes.extend_from_slice(&0u32.to_le_bytes());
    if let Some(mut paired) = decode(&bytes) {
        let dxil = std::mem::replace(&mut paired.dxil, shader.dxil.clone());
        if paired == shader && dxil.starts_with(b"DXBC") {
            shader.dxil = dxil;
            tracing::info!(hash, "using paired Wave32 bytecode with matching shader bindings");
            return shader;
        }
    }
    tracing::warn!(hash, "paired shader entry did not match the translated shader bindings");
    shader
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader))
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    // The key's input is the build, then the container: hashed in two
    // parts, put together only if it has to be translated.
    let input: [&[u8]; 2] = [&build[..], container];
    let converter = Translate {
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        // A cache that cannot be used for this shader (its file held by
        // another process for a moment: os error 32, seen after the warm-up
        // processes of an earlier run were ended) was the shader's error,
        // and every draw with it was dropped for the whole run. It is
        // translated without the cache then (a translation that fails fails
        // the same way again, and that error is the shader's).
        let path = match cache.get_or_convert_parts(&converter, &input) {
            Ok(path) => path,
            Err(e) => {
                let translated = (converter.translate)(container);
                if translated.is_ok() {
                    tracing::warn!(error = %format!("{e:#}"), "the shader cache could not be used for a shader: translated without it");
                }
                MISSES.fetch_add(1, Ordering::Relaxed);
                return translated;
            }
        };
        if let Some(shader) = std::fs::read(&path).ok().and_then(decode_owned) {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    out
}

#[cfg(any(test, feature = "diagnostics"))]
fn decode(bytes: &[u8]) -> Option<HostShader> {
    let (mut shader, dxil) = decode_parts(bytes)?;
    shader.dxil = bytes[dxil].to_vec();
    Some(shader)
}

/// [`decode`] of a cache file's bytes read whole: the host code is moved to
/// the front of the file's own buffer, which becomes the shader's `dxil`,
/// instead of being copied out of it (after XCL's 3ceadfb6, "reuse unsplit
/// cache file buffers": about half the heap's peak while warm caches load,
/// and 27-35% faster loads of 4-16 MiB there). Every shader of a warm cache
/// was a buffer of the file's size and another of its code's, the first
/// freed at once: tens of kilobytes each, past the size the process heap's
/// low-fragmentation buckets serve, which is what slows later allocations.
fn decode_owned(mut bytes: Vec<u8>) -> Option<HostShader> {
    let (mut shader, dxil) = decode_parts(&bytes)?;
    let len = dxil.len();
    bytes.copy_within(dxil, 0);
    bytes.truncate(len);
    shader.dxil = bytes;
    Some(shader)
}

/// A cache file's shader, but for its host code (left empty), and where in
/// `bytes` that code lies.
fn decode_parts(bytes: &[u8]) -> Option<(HostShader, std::ops::Range<usize>)> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = {
        let n = r.word()? as usize;
        let at = bytes.len() - r.0.len();
        r.take(n)?;
        at..at + n
    };
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some((HostShader {
        stage,
        dxil: Vec::new(),
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
    }, dxil))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The masked form of a pixel program ([`host_shader_masked`]) has keys of its own, one for
    /// each row its position is read from, under every build; the plain one keeps its key.
    #[test]
    fn the_masked_form_never_shares_a_key_with_the_plain_one() {
        let rows = [None, Some(0), Some(1), Some(2)];
        let mut seen = Vec::new();
        for build in [[7u8; 32], [8u8; 32]] {
            assert_eq!(mask_key(build, None), build);
            seen.push(build);
            for position_row in rows {
                seen.push(mask_key(build, Some(PixelMask { position_row })));
            }
        }
        for (i, k) in seen.iter().enumerate() {
            assert!(seen[..i].iter().all(|other| other != k), "key {i} is another's");
        }
    }

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            half_views: vec![(0, 8), (4, 0)],
        }
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH1 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        // The file's own buffer, its code moved to the front: the same shader.
        assert_eq!(decode_owned(bytes.clone()), Some(shader()));
        assert_eq!(decode_owned(bytes[..bytes.len() - 1].to_vec()), None);
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }
}
