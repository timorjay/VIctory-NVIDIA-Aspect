//! Fingerprint of the translator's own source, for the shader cache key
//! (`victory-gpu`'s `shader_cache`): a rebuilt executable whose translator did
//! not change keeps its cached translations. Also lists every `VICTORY_*`
//! switch the translator reads, whose values join the key at run time.
//! Reads only this crate's `src` folder; writes nothing but cargo directives.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// FNV-1a, 64 bits, two lanes with different offsets: a mismatch only costs
/// a cache miss, so this need not be cryptographic.
fn fnv(state: &mut [u64; 2], bytes: &[u8]) {
    for &b in bytes {
        for (i, s) in state.iter_mut().enumerate() {
            *s ^= u64::from(b) ^ (i as u64 * 0x9e);
            *s = s.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn main() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let mut list = Vec::new();
    files(&src, &mut list);
    list.sort();
    // (Not the files only tests compile: [`test_only`].)
    let sources: Vec<(PathBuf, String)> = list.iter().map(|p| (p.clone(), std::fs::read_to_string(p).unwrap_or_default())).collect();
    list.retain(|p| !test_only(p, &sources));
    let mut state = [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64];
    let mut switches = std::collections::BTreeSet::new();
    for p in &list {
        let rel = p.strip_prefix(&src).unwrap_or(p).to_string_lossy().replace('\\', "/");
        let text = std::fs::read(p).unwrap_or_default();
        fnv(&mut state, rel.as_bytes());
        fnv(&mut state, &(text.len() as u64).to_le_bytes());
        fnv(&mut state, &text);
        let s = String::from_utf8_lossy(&text);
        let mut rest = &s[..];
        while let Some(at) = rest.find("\"VICTORY_") {
            let tail = &rest[at + 1..];
            let end = tail
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .unwrap_or(tail.len());
            if tail[end..].starts_with('"') {
                switches.insert(tail[..end].to_string());
            }
            rest = &tail[end..];
        }
    }
    println!("cargo:rustc-env=VICTORY_SHADER_SOURCE_HASH={:016x}{:016x}", state[0], state[1]);
    let joined: Vec<_> = switches.into_iter().collect();
    println!("cargo:rustc-env=VICTORY_SHADER_SWITCHES={}", joined.join(","));
    test_agility();
}

/// The on-card tests' device, on a Windows 10 build whose own D3D12 runtime
/// stops at Shader Model 6.5: where `cargo xtask agility` put Microsoft's
/// runtime beside the diag build (`<target>/diag/D3D12/D3D12Core.dll`), the
/// test executables export `D3D12SDKVersion` and `D3D12SDKPath` (pointing
/// there from `<target>/<profile>/deps`) as `victory.exe` does
/// (`apps/victory/build.rs`), so the system loader takes it. Without it, the
/// 36 on-card tests failed for want of a Shader Model 6.6 device. The
/// exports are asked for by the test module itself (a linker directive), so
/// the crate's other linked targets (benches) are left as they were.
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
