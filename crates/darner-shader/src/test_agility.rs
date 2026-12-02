//! Standard Agility SDK declarations for the shader unit-test executable.
//! DARNER_TEST_AGILITY=1 exports them at link time. The matching Microsoft
//! runtime must be in D3D12 beside the test executable. No system changes or
//! executable rewriting; ordinary builds keep their normal SDK selection.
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
