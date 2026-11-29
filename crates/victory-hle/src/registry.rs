//! The table of everything we implement.

use std::sync::LazyLock;

use crate::modules;

/// One function we implement, under the name the title imports (`#n` for an
/// ordinal).
#[derive(Debug, Clone, Copy)]
pub struct HleExport {
    pub name: &'static str,
    pub address: usize,
}

/// A group of implementations and the DLL names they answer for.
#[derive(Debug)]
pub struct HleModule {
    /// Human-readable name, e.g. "kernel".
    pub name: &'static str,
    /// Lower-case DLL names served. A trailing `*` matches a prefix, which
    /// covers versioned API sets (`api-ms-win-core-libraryloader-l1-2-0.dll`).
    pub dlls: &'static [&'static str],
    pub exports: Vec<HleExport>,
}

impl HleModule {
    pub fn serves(&self, dll: &str) -> bool {
        self.dlls.iter().any(|pattern| dll_matches(pattern, dll))
    }
}

/// Whether `dll`, in lower case, is `pattern`, or starts with it if it ends
/// in `*`. Without a lower-case copy of the name: the title's calls that
/// name a DLL (`GetModuleHandle`, `GetProcAddress`, `LoadLibrary`) ask this
/// of every module and pattern we have.
pub(crate) fn dll_matches(pattern: &str, dll: &str) -> bool {
    let lower_is = |dll: &[u8], pattern: &[u8]| {
        dll.len() == pattern.len() && dll.iter().zip(pattern).all(|(d, p)| d.to_ascii_lowercase() == *p)
    };
    match pattern.strip_suffix('*') {
        Some(prefix) => dll.len() >= prefix.len() && lower_is(&dll.as_bytes()[..prefix.len()], prefix.as_bytes()),
        None => lower_is(dll.as_bytes(), pattern.as_bytes()),
    }
}

/// Declares an export whose Rust name equals the imported name.
#[macro_export]
macro_rules! hle_export {
    ($f:ident) => {
        $crate::HleExport {
            name: stringify!($f),
            address: $f as *const () as usize,
        }
    };
}

static REGISTRY: LazyLock<Vec<HleModule>> = LazyLock::new(modules::all);

/// All modules we implement.
pub fn registry() -> &'static [HleModule] {
    &REGISTRY
}

pub(crate) fn lookup(dll: &str, name: &str) -> Option<usize> {
    registry()
        .iter()
        .filter(|m| m.serves(dll))
        .flat_map(|m| m.exports.iter())
        .find(|e| e.name == name)
        .map(|e| e.address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_names_are_unique_per_dll_pattern() {
        for module in registry() {
            let mut names: Vec<_> = module.exports.iter().map(|e| e.name).collect();
            names.sort_unstable();
            let before = names.len();
            names.dedup();
            assert_eq!(
                before,
                names.len(),
                "duplicate export in module {}",
                module.name
            );
        }
    }

    #[test]
    fn api_set_prefix_matching() {
        let m = HleModule {
            name: "t",
            dlls: &["api-ms-win-core-libraryloader-*"],
            exports: vec![],
        };
        assert!(m.serves("API-MS-WIN-CORE-LIBRARYLOADER-L1-2-0.dll"));
        assert!(!m.serves("api-ms-win-core-file-l1-1-0.dll"));
    }

    /// As a lower-case copy of the name compared with the pattern was.
    #[test]
    fn dll_names_match_as_their_lower_case() {
        let old = |pattern: &str, dll: &str| {
            let dll = dll.to_ascii_lowercase();
            match pattern.strip_suffix('*') {
                Some(prefix) => dll.starts_with(prefix),
                None => dll == pattern,
            }
        };
        let patterns = ["kernel32.dll", "api-ms-win-core-*", "vcruntime140*", "*", "", "Upper.dll", "Upper*", "\u{e9}t\u{e9}.dll"];
        let names = [
            "kernel32.dll", "KERNEL32.DLL", "Kernel32.dll ", "kernel32", "api-ms-win-core-synch-l1-2-0.dll", "API-MS-WIN-CORE-",
            "api-ms-win-cor", "vcruntime140_1.dll", "", "upper.dll", "Upper.dll", "\u{c9}t\u{e9}.dll", "\u{e9}t\u{e9}.DLL", "\u{e9}",
        ];
        for pattern in patterns {
            for name in names {
                assert_eq!(dll_matches(pattern, name), old(pattern, name), "{pattern:?} {name:?}");
            }
        }
    }
}
