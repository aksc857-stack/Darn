//! Standard Agility SDK declarations for this crate's unit-test executable.
//! DARNER_TEST_AGILITY=1 asks build.rs to export them at link time. The matching
//! Microsoft runtime must be in D3D12 beside the executable before it starts.
//! No executable rewriting, developer-mode change or system installation.
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static D3D12SDKVersion: u32 = 614;

#[repr(transparent)]
pub struct SdkPath(*const std::ffi::c_char);
// SAFETY: points at an immutable process-lifetime C string.
unsafe impl Sync for SdkPath {}

#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static D3D12SDKPath: SdkPath = SdkPath(c".\\D3D12\\".as_ptr());
