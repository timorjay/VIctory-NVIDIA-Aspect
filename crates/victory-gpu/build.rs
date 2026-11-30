//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn main() {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.join("..");
    let root = crates.join("..");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("victory-shader/Cargo.toml"),
        here.join("src/shader_cache.rs"),
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("victory-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    files(&source, &mut all);
    // (Not the files only the translator's tests compile: [`test_only`].)
    let sources: Vec<(PathBuf, String)> = all
        .iter()
        .filter(|p| p.starts_with(&source) && p.extension().is_some_and(|x| x == "rs"))
        .map(|p| (p.clone(), std::fs::read_to_string(p).unwrap_or_default()))
        .collect();
    all.retain(|p| !(p.starts_with(&source) && test_only(p, &sources)));
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        // Names and line endings as they are in every checkout.
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bytes: Vec<u8> = std::fs::read(path).unwrap_or_default().into_iter().filter(|&b| b != 13).collect();
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VICTORY_TRANSLATOR={}", hash.finalize().to_hex());
    test_agility();
}

/// The on-card tests' device on a Windows 10 build whose own D3D12 runtime
/// stops at Shader Model 6.5: as in `victory-shader`'s build script, the
/// test executables export `D3D12SDKVersion` and `D3D12SDKPath` (Microsoft's
/// runtime beside the diag build, `cargo xtask agility`), as `victory.exe`
/// does. The exports are asked for by the test module itself
/// (a linker directive), so the crate's other linked targets (integration
/// tests, benches) are left as they were.
fn test_agility() {
    println!("cargo:rustc-check-cfg=cfg(victory_test_agility)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    // OUT_DIR is <target>/<profile>/build/<package>-<hash>/out.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let Some(target) = out.ancestors().nth(4) else {
        return;
    };
    let core = target.join("diag").join("D3D12").join("D3D12Core.dll");
    if core.is_file() {
        println!("cargo:rerun-if-changed={}", core.display());
        println!("cargo:rustc-cfg=victory_test_agility");
    }
}

/// Whether `file` is compiled only into test executables: every declaration
/// in `sources` (each file's text) that loads it (`mod <stem>;` with or
/// without `pub`, or `#[path = "<name>"]`) has `#[cfg(test)]` or
/// `#[cfg(all(test, ..))]` among the attributes and comments just above it,
/// and there is at least one. Such a file cannot change a translation, so
/// it is left out of the fingerprint: an edit to tests alone no longer
/// throws away every cached translation (about 11 minutes of warming a side
/// in the A/B runs of 30 Nov). Anything not shown to be test-only counts.
fn test_only(file: &Path, sources: &[(PathBuf, String)]) -> bool {
    let (Some(name), Some(stem)) = (
        file.file_name().and_then(|n| n.to_str()),
        file.file_stem().and_then(|n| n.to_str()),
    ) else {
        return false;
    };
    let by_mod = format!("mod {stem};");
    let by_path = format!("#[path = \"{name}\"]");
    let mut found = false;
    for (_, text) in sources {
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        for (i, line) in lines.iter().enumerate() {
            let declares = *line == by_mod
                || (line.starts_with("pub") && line.ends_with(&format!(" {by_mod}")))
                || *line == by_path;
            if !declares {
                continue;
            }
            found = true;
            let gated = lines[..i]
                .iter()
                .rev()
                .take_while(|a| a.starts_with("#[") || a.starts_with("//"))
                .any(|a| a.starts_with("#[cfg(test)]") || a.starts_with("#[cfg(all(test,"));
            if !gated {
                return false;
            }
        }
    }
    found
}
