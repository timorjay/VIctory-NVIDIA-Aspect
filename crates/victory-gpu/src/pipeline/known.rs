//! Every pipeline the title has ever created, kept on disk
//! (`VICTORY_PIPELINE_BOOK=1`), and their host pipelines made ahead of a run
//! (`victory warm`), so that the driver's own cache on disk has them before
//! a draw asks for one.
//!
//! The title creates 84,000 pipelines while it loads and draws with some
//! 2,000 of them; which ones is known from earlier runs (`library`), and
//! those are made during loading. One met for the first time (a place never
//! seen, or everything after a change of the translator or of the driver) is
//! compiled when a draw wants it. Making all of them in the running title
//! (`VICTORY_EARLY_ALL=1`) ended it inside the driver's compiler; made here,
//! a compiler that crashes or hangs ends a child process, costs that pipeline
//! alone and is named in `warm-bad.txt`.
//!
//! Two files beside the library, both only ever added to (a torn end is cut
//! off): `known-shaders.bin` (stage, hash, length, container) and
//! `known-pipelines.bin` (length, then the key, the shaders' stages and
//! hashes, and the graphics state). They hold the title's own code: they stay
//! in the cache folder.
//!
//! What it costs is in its line "title pipelines written down" (every 2 s
//! while there is something new): the bytes each write appended, and since
//! the start the pipelines noted, the new ones, the time the notes took on
//! the title's threads and all that was written.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

const SHADERS: &str = "known-shaders.bin";
const PIPELINES: &str = "known-pipelines.bin";
/// Stages by their number in the files.
const STAGES: [&str; 8] =
    ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// `VICTORY_PIPELINE_BOOK=1`: the pipelines the title creates are kept.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_BOOK").is_some_and(|v| v == "1"))
}

struct Book {
    dir: PathBuf,
    keys: HashSet<[u8; 16]>,
    shaders: HashSet<[u8; 32]>,
    /// Not yet written: shaders, then pipelines.
    new: [Vec<u8>; 2],
    added: usize,
}

static BOOK: OnceLock<Option<Mutex<Book>>> = OnceLock::new();

fn book() -> Option<&'static Mutex<Book>> {
    BOOK.get_or_init(|| {
        let dir = super::library::folder().filter(|_| on())?;
        std::fs::create_dir_all(&dir).ok()?;
        let mut keys = HashSet::new();
        let mut shaders = HashSet::new();
        let ends = [
            walk_shaders(&dir, |_, hash, _, _| {
                shaders.insert(hash);
            }),
            walk_pipelines(&dir, |_, bytes| {
                keys.extend(bytes.first_chunk::<16>().copied());
            }),
        ];
        for (file, end) in [SHADERS, PIPELINES].iter().zip(ends) {
            let path = dir.join(file);
            if std::fs::metadata(&path).is_ok_and(|m| m.len() > end)
                && let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path)
            {
                let _ = f.set_len(end);
            }
        }
        tracing::info!(pipelines = keys.len(), shaders = shaders.len(), "title pipelines known from earlier runs");
        let spawned = std::thread::Builder::new().name("victory-known".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                flush();
            }
        });
        spawned.ok()?;
        Some(Mutex::new(Book { dir, keys, shaders, new: Default::default(), added: 0 }))
    })
    .as_ref()
}

/// What the book cost since the start: title pipelines it was told of, of
/// them those new to it, the microseconds [`note`] took on the title's
/// threads, the bytes written (shaders' file, pipelines' file), and the
/// pipelines left out because a new container was gone.
static NOTED: AtomicU64 = AtomicU64::new(0);
static NEW: AtomicU64 = AtomicU64::new(0);
static NOTE_US: AtomicU64 = AtomicU64::new(0);
static WRITTEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// The title created a pipeline.
///
/// Each container is named by its whole BLAKE3, which the shader table
/// worked out when it first saw it (`Shader::full`), and read only when the
/// book does not have it yet: that is at the first pipeline the title creates
/// with it, before any pipeline with it is made, so before its translation
/// lets the container go (the title's other pipelines with it find it in the
/// book). Each note copied every container of the pipeline and hashed it
/// again, under the book's lock, at each of the 84,000 pipelines the title
/// creates while it loads (estimated: two containers a pipeline, of ~10 KB
/// each by the 16,969 containers of 176 MB the session of 1 Dec held, about
/// 1.7 GB copied and hashed), and every container was kept for the whole run
/// (`keeps_containers`).
pub(super) fn note(key: &str, shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) {
    /// Adds the time from its making to its drop to [`NOTE_US`].
    struct Timed(std::time::Instant);
    impl Drop for Timed {
        fn drop(&mut self) {
            NOTE_US.fetch_add(self.0.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
    let Some(book) = book() else { return };
    let _timed = Timed(std::time::Instant::now());
    NOTED.fetch_add(1, Ordering::Relaxed);
    let mut id = [0u8; 16];
    for (at, b) in id.iter_mut().enumerate() {
        *b = key.get(2 * at..2 * at + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0);
    }
    let mut book = book.lock().unwrap_or_else(|e| e.into_inner());
    if shaders.is_empty() || book.keys.contains(&id) {
        return;
    }
    let mut entry = id.to_vec();
    entry.push(shaders.len() as u8);
    // The containers new to the book: stage, hash, bytes.
    let mut containers: Vec<(u8, [u8; 32], Vec<u8>)> = Vec::new();
    for s in shaders {
        let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u8;
        entry.push(stage);
        entry.extend(s.full);
        if !book.shaders.contains(&s.full) && !containers.iter().any(|(_, hash, _)| *hash == s.full) {
            let Some(container) = s.container() else {
                // (Not expected: see above. Left out rather than written
                // with no code; the next run notes it again.)
                LEFT_OUT.fetch_add(1, Ordering::Relaxed);
                return;
            };
            containers.push((stage, s.full, container));
        }
    }
    book.keys.insert(id);
    for (stage, hash, container) in containers {
        book.shaders.insert(hash);
        let new = &mut book.new[0];
        new.push(stage);
        new.extend(hash);
        new.extend((container.len() as u32).to_le_bytes());
        new.extend(&container);
    }
    entry.push(u8::from(graphics.is_some()));
    if let Some(g) = graphics {
        g.put(&mut entry);
    }
    book.new[1].extend((entry.len() as u32).to_le_bytes());
    book.new[1].extend(entry);
    book.added += 1;
    NEW.fetch_add(1, Ordering::Relaxed);
}

/// Writes what was noted.
fn flush() {
    let Some(Some(book)) = BOOK.get() else { return };
    let (dir, new, added) = {
        let mut book = book.lock().unwrap_or_else(|e| e.into_inner());
        if book.added == 0 {
            return;
        }
        (book.dir.clone(), std::mem::take(&mut book.new), std::mem::take(&mut book.added))
    };
    for ((file, bytes), written) in [SHADERS, PIPELINES].iter().zip(&new).zip(&WRITTEN) {
        let done = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(file))
            .and_then(|mut f| f.write_all(bytes));
        if let Err(e) = done {
            tracing::warn!(error = %e, file, "title pipelines not written down");
            return;
        }
        written.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    }
    // What the book costs (`VICTORY_PIPELINE_BOOK=1`): what this write
    // appended, and since the start what was written and what the notes took
    // on the title's threads (once the title has loaded, only pipelines it
    // creates later are noted, and only new ones are written).
    tracing::info!(
        pipelines = added,
        shader_kb = new[0].len() >> 10,
        pipeline_kb = new[1].len() >> 10,
        noted = NOTED.load(Ordering::Relaxed),
        new = NEW.load(Ordering::Relaxed),
        note_ms = NOTE_US.load(Ordering::Relaxed) / 1000,
        written_mb = (WRITTEN[0].load(Ordering::Relaxed) + WRITTEN[1].load(Ordering::Relaxed)) >> 20,
        left_out = LEFT_OUT.load(Ordering::Relaxed),
        "title pipelines written down"
    );
}

/// Calls `f` with each container's stage, hash, place and length; where the
/// last whole one ends.
fn walk_shaders(dir: &Path, mut f: impl FnMut(u8, [u8; 32], u64, u32)) -> u64 {
    let Ok(file) = std::fs::File::open(dir.join(SHADERS)) else { return 0 };
    let len = file.metadata().map_or(0, |m| m.len());
    let mut file = std::io::BufReader::new(file);
    let mut at = 0;
    let mut head = [0u8; 37];
    while file.read_exact(&mut head).is_ok() {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]);
        if at + 37 + u64::from(size) > len || file.seek_relative(i64::from(size)).is_err() {
            break;
        }
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..33]);
        f(head[0], hash, at + 37, size);
        at += 37 + u64::from(size);
    }
    at
}

/// Calls `f` with each pipeline's number and entry; where the last whole one
/// ends.
fn walk_pipelines(dir: &Path, mut f: impl FnMut(usize, &[u8])) -> u64 {
    let bytes = std::fs::read(dir.join(PIPELINES)).unwrap_or_default();
    let (mut at, mut n) = (0, 0);
    while let Some(head) = bytes.get(at..at + 4) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(entry) = bytes.get(at + 4..at + 4 + size) else { break };
        f(n, entry);
        (at, n) = (at + 4 + size, n + 1);
    }
    at as u64
}

/// How many pipelines are known in `dir`.
pub fn count(dir: &Path) -> usize {
    let mut n = 0;
    walk_pipelines(dir, |_, _| n += 1);
    n
}

/// The key of each pipeline known in `dir`, as the early list has it.
pub fn keys(dir: &Path) -> Vec<String> {
    let mut all = Vec::new();
    walk_pipelines(dir, |_, e| {
        all.push(e.get(..16).unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect());
    });
    all
}

/// What a driver's cached pipelines depend on besides the title's: the
/// translator with its settings, and the driver.
pub fn fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    h.update(&crate::shader_cache::translation());
    if let Some(host) = crate::host::host() {
        h.update(&host.driver().to_le_bytes());
    }
    h.finalize().to_hex()[..16].to_owned()
}

/// What a driver's cached pipelines depend on besides what is in each of them
/// (its library name, [`names`]): the driver. Not the translator: a pipeline
/// whose translated code and root signature a change of the translator or of
/// its settings left as they were keeps its name, and the driver keeps it by
/// those bytes. (The tag keeps these marks apart from [`fingerprint`]'s.)
/// From trustno1-coder/VIctory-NVIDIA dc31a059b9 (PR #2731, dyshay; GPL-3.0),
/// without the program, card and sampler order that tree adds.
pub fn made_for() -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"by name\n");
    if let Some(host) = crate::host::host() {
        h.update(&host.driver().to_le_bytes());
    }
    h.finalize().to_hex()[..16].to_owned()
}

/// The library name of each pipeline of `which` (numbers in the file), in
/// that order, as [`make`] would give it (`HostPipeline::name_of`): the hash
/// of its translated code, root signature and graphics state. `None` where
/// it has no host pipeline here (a translation that fails, a stage the host
/// lacks) or its naming panicked. Named on `threads` threads, with nothing
/// loaded or compiled; each shader is translated once (the shader table is
/// shared) and its translation written to the shader cache
/// ([`use_translations`]), where the processes that make the pipelines then
/// find it. The shader table is let go after.
/// From trustno1-coder/VIctory-NVIDIA dc31a059b9 (PR #2731, dyshay; GPL-3.0).
pub fn names(dir: &Path, which: &[usize], threads: usize) -> Vec<Option<String>> {
    use std::sync::atomic::AtomicUsize;
    if which.is_empty() {
        return Vec::new();
    }
    let mut places = HashMap::new();
    walk_shaders(dir, |_, hash, at, len| {
        places.insert(hash, (at, len));
    });
    let wanted: HashMap<usize, usize> = which.iter().enumerate().map(|(i, &n)| (n, i)).collect();
    let mut entries = vec![Vec::new(); which.len()];
    walk_pipelines(dir, |n, bytes| {
        if let Some(&i) = wanted.get(&n) {
            entries[i] = bytes.to_vec();
        }
    });
    let threads = threads.clamp(1, which.len().max(1));
    // (Taken one at a time: a translation takes from a millisecond to seconds.)
    let next = AtomicUsize::new(0);
    let (places, entries, next) = (&places, &entries, &next);
    let mut named = vec![None; which.len()];
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(move || {
                    {
                        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
                        // SAFETY: this thread's own priority. (Below the PC's other work, as the
                        // workers' processes are.)
                        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
                    }
                    let mut out = Vec::new();
                    let Ok(mut file) = std::fs::File::open(dir.join(SHADERS)) else { return out };
                    let mut read = |hash: &[u8; 32]| {
                        let &(at, len) = places.get(hash)?;
                        let mut bytes = vec![0; len as usize];
                        file.seek(SeekFrom::Start(at)).ok()?;
                        file.read_exact(&mut bytes).ok()?;
                        Some(bytes)
                    };
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(entry) = entries.get(i) else { break };
                        // (A translator that panics costs this pipeline its name: it is made as before.)
                        let name = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            parse(entry, &mut read).and_then(|(shaders, g)| HostPipeline::name_of(&shaders, g.as_deref()))
                        }))
                        .ok()
                        .flatten();
                        out.push((i, name));
                    }
                    out
                })
            })
            .collect();
        for worker in workers {
            for (i, name) in worker.join().unwrap_or_default() {
                named[i] = name;
            }
        }
    });
    super::forget_shaders();
    named
}

/// Milliseconds this process has spent translating so far
/// (`crate::shader_cache::translating_ms`).
pub fn translating_ms() -> f64 {
    crate::shader_cache::translating_ms()
}

/// The translations of 250 ms or more since the last call
/// (`crate::shader_cache::take_slow_translations`): program, milliseconds,
/// forms tried.
pub fn take_slow_translations() -> Vec<(String, f64, u32)> {
    crate::shader_cache::take_slow_translations()
}

/// The pipeline library in `dir` (the run's pipelines folder) is read, never
/// written: a pipeline it holds is loaded, not compiled
/// (`super::library::use_pipeline_library_read_only`).
pub fn use_library_read_only(dir: PathBuf) {
    super::library::use_pipeline_library_read_only(dir);
}

/// The translations of earlier runs are in `dir` (what is made here is the
/// driver's to keep; the library is only read, [`use_library_read_only`]).
pub fn use_translations(dir: PathBuf) {
    crate::shader_cache::use_shader_cache(dir);
}

/// The static samplers are made in the order of the list in `dir` (the
/// library's folder), which is only read, as a run makes them
/// ([`super::samplers::read_order_from`]).
pub fn use_sampler_order(dir: PathBuf) {
    super::samplers::read_order_from(dir);
}

/// Makes the host pipelines of those of `which` (numbers in the file) and
/// lets each go again: the driver's cache on disk keeps them. `each` is told
/// the number before, and what came of it after: milliseconds, whether
/// there is one, and the milliseconds of them spent translating.
pub fn make(dir: &Path, which: &[usize], mut each: impl FnMut(usize, Option<(f64, bool, f64)>)) {
    let mut places = HashMap::new();
    walk_shaders(dir, |stage, hash, at, len| {
        places.insert(hash, (stage, at, len));
    });
    let Ok(mut file) = std::fs::File::open(dir.join(SHADERS)) else { return };
    let wanted: HashSet<usize> = which.iter().copied().collect();
    let mut entries = HashMap::new();
    walk_pipelines(dir, |n, bytes| {
        if wanted.contains(&n) {
            entries.insert(n, bytes.to_vec());
        }
    });
    let mut read = |hash: &[u8; 32]| {
        let &(_, at, len) = places.get(hash)?;
        let mut bytes = vec![0; len as usize];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    };
    for n in which {
        let Some(entry) = entries.get(n) else { continue };
        each(*n, None);
        let began = std::time::Instant::now();
        let translating = crate::shader_cache::translating_ms();
        let made = parse(entry, &mut read)
            .and_then(|(shaders, g)| HostPipeline::new(&shaders, g.as_deref()))
            .is_some();
        let translated = crate::shader_cache::translating_ms() - translating;
        each(*n, Some((began.elapsed().as_secs_f64() * 1e3, made, translated)));
    }
}

#[allow(clippy::type_complexity)]
fn parse(
    entry: &[u8],
    read: &mut impl FnMut(&[u8; 32]) -> Option<Vec<u8>>,
) -> Option<(Vec<Arc<Shader>>, Option<Box<GraphicsState>>)> {
    let mut rest = entry.get(16..)?;
    let (&count, after) = rest.split_first()?;
    rest = after;
    let mut shaders = Vec::new();
    for _ in 0..count {
        let (head, after) = rest.split_first_chunk::<33>()?;
        rest = after;
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..]);
        shaders.push(super::shader(STAGES.get(usize::from(head[0]))?, &read(&hash)?));
    }
    let (&graphics, rest) = rest.split_first()?;
    let g = match graphics {
        0 => None,
        _ => Some(Box::new(GraphicsState::get(rest)?)),
    };
    Some((shaders, g))
}

/// Calls `$f` with each number of a graphics state but its input elements',
/// as a place of 32 bits, in one order.
macro_rules! numbers {
    ($g:expr, $f:ident) => {{
        $f!($g.blend.AlphaToCoverageEnable.0);
        $f!($g.blend.IndependentBlendEnable.0);
        for t in &mut $g.blend.RenderTarget {
            $f!(t.BlendEnable.0);
            $f!(t.LogicOpEnable.0);
            $f!(t.SrcBlend.0);
            $f!(t.DestBlend.0);
            $f!(t.BlendOp.0);
            $f!(t.SrcBlendAlpha.0);
            $f!(t.DestBlendAlpha.0);
            $f!(t.BlendOpAlpha.0);
            $f!(t.LogicOp.0);
            $f!(t.RenderTargetWriteMask);
        }
        $f!($g.sample_mask);
        $f!($g.rasterizer.FillMode.0);
        $f!($g.rasterizer.CullMode.0);
        $f!($g.rasterizer.FrontCounterClockwise.0);
        $f!($g.rasterizer.DepthBias);
        $f!($g.rasterizer.DepthClipEnable.0);
        $f!($g.rasterizer.MultisampleEnable.0);
        $f!($g.rasterizer.AntialiasedLineEnable.0);
        $f!($g.rasterizer.ForcedSampleCount);
        $f!($g.rasterizer.ConservativeRaster.0);
        $f!($g.depth.DepthEnable.0);
        $f!($g.depth.DepthWriteMask.0);
        $f!($g.depth.DepthFunc.0);
        $f!($g.depth.StencilEnable.0);
        $f!($g.depth.StencilReadMask);
        $f!($g.depth.StencilWriteMask);
        for face in [&mut $g.depth.FrontFace, &mut $g.depth.BackFace] {
            $f!(face.StencilFailOp.0);
            $f!(face.StencilDepthFailOp.0);
            $f!(face.StencilPassOp.0);
            $f!(face.StencilFunc.0);
        }
        $f!($g.strip_cut.0);
        $f!($g.topology.0);
        $f!($g.targets.NumRenderTargets);
        for format in &mut $g.targets.RTFormats {
            $f!(format.0);
        }
        $f!($g.depth_format.0);
        $f!($g.samples.Count);
        $f!($g.samples.Quality);
    }};
}

impl GraphicsState {
    /// The state as bytes.
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.depth_bounds));
        for f in [self.rasterizer.DepthBiasClamp, self.rasterizer.SlopeScaledDepthBias] {
            out.extend(f.to_le_bytes());
        }
        let mut plain = GraphicsState {
            blend: self.blend,
            sample_mask: self.sample_mask,
            rasterizer: self.rasterizer,
            depth: self.depth,
            strip_cut: self.strip_cut,
            topology: self.topology,
            targets: self.targets,
            depth_format: self.depth_format,
            samples: self.samples,
            ..Default::default()
        };
        macro_rules! write {
            ($x:expr) => {
                out.extend(($x as u32).to_le_bytes())
            };
        }
        numbers!(plain, write);
        out.push(self.inputs.len() as u8);
        for (e, name) in self.inputs.iter().zip(&self.names) {
            let name = name.as_bytes();
            out.push(name.len() as u8);
            out.extend(name);
            for v in [
                e.SemanticIndex,
                e.Format.0 as u32,
                e.InputSlot,
                e.AlignedByteOffset,
                e.InputSlotClass.0 as u32,
                e.InstanceDataStepRate,
            ] {
                out.extend(v.to_le_bytes());
            }
        }
    }

    fn get(bytes: &[u8]) -> Option<GraphicsState> {
        let mut g = GraphicsState::default();
        let (&bounds, mut rest) = bytes.split_first()?;
        g.depth_bounds = bounds != 0;
        let mut next = || {
            let (head, after) = rest.split_first_chunk::<4>()?;
            rest = after;
            Some(u32::from_le_bytes(*head))
        };
        g.rasterizer.DepthBiasClamp = f32::from_bits(next()?);
        g.rasterizer.SlopeScaledDepthBias = f32::from_bits(next()?);
        macro_rules! read {
            ($x:expr) => {
                $x = next()? as _
            };
        }
        numbers!(g, read);
        let (&count, mut rest) = rest.split_first()?;
        let mut elements = Vec::new();
        for _ in 0..count {
            let (&len, after) = rest.split_first()?;
            let (name, after) = after.split_at_checked(usize::from(len))?;
            let (numbers, after) = after.split_first_chunk::<24>()?;
            rest = after;
            let mut v = [0u32; 6];
            for (v, b) in v.iter_mut().zip(numbers.chunks_exact(4)) {
                *v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            elements.push((CString::new(name).ok()?, v));
        }
        g.names = elements.iter().map(|e| e.0.clone()).collect();
        g.inputs = g
            .names
            .iter()
            .zip(&elements)
            .map(|(name, (_, v))| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: v[0],
                Format: DXGI_FORMAT(v[1] as i32),
                InputSlot: v[2],
                AlignedByteOffset: v[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(v[4] as i32),
                InstanceDataStepRate: v[5],
            })
            .collect();
        Some(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_comes_back_as_it_was() {
        let mut g = GraphicsState { sample_mask: 7, depth_bounds: true, ..Default::default() };
        g.rasterizer.DepthBias = -3;
        g.rasterizer.SlopeScaledDepthBias = 1.25;
        g.blend.RenderTarget[3].RenderTargetWriteMask = 5;
        g.depth.StencilReadMask = 9;
        g.targets.NumRenderTargets = 2;
        g.targets.RTFormats[1] = DXGI_FORMAT_R8_UNORM;
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        g.names = vec![CString::new("POSITION").unwrap(), CString::new("T").unwrap()];
        g.inputs = g
            .names
            .iter()
            .enumerate()
            .map(|(n, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: n as u32,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 2,
                AlignedByteOffset: D3D12_APPEND_ALIGNED_ELEMENT,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                InstanceDataStepRate: 4,
            })
            .collect();
        let mut bytes = Vec::new();
        g.put(&mut bytes);
        let back = GraphicsState::get(&bytes).expect("whole");
        assert_eq!(back.describe(), g.describe());
        assert!(GraphicsState::get(&bytes[..bytes.len() - 1]).is_none());
        assert!(GraphicsState::get(&bytes[..9]).is_none());
    }

    #[test]
    fn a_torn_end_is_not_read() {
        let dir = std::env::temp_dir().join(format!("victory-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = Vec::new();
        for n in 0..3u8 {
            bytes.extend(20u32.to_le_bytes());
            bytes.extend([n; 20]);
        }
        std::fs::write(dir.join(PIPELINES), &bytes[..bytes.len() - 5]).unwrap();
        assert_eq!(count(&dir), 2);
        assert_eq!(keys(&dir)[1], "01".repeat(16));
        assert_eq!(walk_pipelines(&dir, |_, _| ()), 48);
        let mut shader = vec![5u8];
        shader.extend([9; 32]);
        shader.extend(4u32.to_le_bytes());
        shader.extend([1, 2, 3, 4]);
        let one = shader.len() as u64;
        shader.extend_from_slice(&shader.clone()[..20]);
        std::fs::write(dir.join(SHADERS), &shader).unwrap();
        let mut seen = Vec::new();
        assert_eq!(walk_shaders(&dir, |stage, hash, at, len| seen.push((stage, hash[0], at, len))), one);
        assert_eq!(seen, [(5, 9, 37, 4)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
