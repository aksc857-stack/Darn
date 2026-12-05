#![cfg_attr(all(test, windows, darner_test_agility), allow(linker_messages))]

//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

/// Opt-in Windows 10 SM 6.6 unit-test Agility SDK exports, enabled only when
/// `DARNER_TEST_AGILITY_DIR` points to a local folder containing `D3D12Core.dll`.
#[cfg(all(test, windows, darner_test_agility))]
mod test_agility {
    #[repr(transparent)]
    pub struct D3d12SdkPath(*const u8);

    // SAFETY: points to a `'static` NUL-terminated byte string literal.
    unsafe impl Sync for D3d12SdkPath {}

    const fn parse_sdk_version(s: &str) -> u32 {
        let bytes = s.as_bytes();
        let mut out = 0u32;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            assert!(b >= b'0' && b <= b'9', "invalid TEST_AGILITY_SDK_VERSION");
            out = out * 10 + (b - b'0') as u32;
            i += 1;
        }
        out
    }

    #[unsafe(no_mangle)]
    #[used]
    #[allow(non_upper_case_globals)]
    pub static D3D12SDKVersion: u32 = parse_sdk_version(env!("TEST_AGILITY_SDK_VERSION"));

    #[unsafe(no_mangle)]
    #[used]
    #[allow(non_upper_case_globals)]
    pub static D3D12SDKPath: D3d12SdkPath = D3d12SdkPath(c".\\D3D12\\".as_ptr().cast::<u8>());

    #[cfg(target_env = "msvc")]
    #[used]
    #[unsafe(link_section = ".drectve")]
    static D3D12_AGILITY_EXPORTS: [u8; 56] =
        *b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA ";
}

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod fold;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;
#[cfg(test)]
mod oracle64;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, LooseMetadata, NativeProgram, ResourceType, RootParam, RootType, UsedResource,
    loose_compute, loose_metadata, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}
