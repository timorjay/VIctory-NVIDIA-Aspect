//! The on-card tests' D3D12 runtime: Microsoft's, beside the diag build
//! (`build.rs` `test_agility`; the version `apps/victory` exports). Compiled
//! into test executables only.
#![allow(non_upper_case_globals)]

#[unsafe(no_mangle)]
pub static D3D12SDKVersion: u32 = 620;

#[repr(transparent)]
pub struct SdkPath(*const std::ffi::c_char);
// SAFETY: the pointer addresses an immutable static C string.
unsafe impl Sync for SdkPath {}

/// From `<target>/<profile>/deps`, where test executables are made.
#[unsafe(no_mangle)]
pub static D3D12SDKPath: SdkPath = SdkPath(c"..\\..\\diag\\D3D12\\".as_ptr());

/// The test executable exports both, as the system loader reads them:
/// a directive to the linker from this object, not a build script's
/// link argument (that would reach the crate's other linked targets).
#[unsafe(link_section = ".drectve")]
#[used]
static EXPORTS: [u8; 61] = *b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA      ";
