//! Optional spatial ordering of compute groups, without changing their work.
//! December 2026 saved RTX4080 profiles show texture-load stalls in full-screen
//! compute and L2 hit rates around69-75% in two candidate ranges. Those counters
//! do not prove a gain; this prototype must be measured with matching outputs.
//! The idea is thread-group tiling described by NVIDIA (2020):
//! https://developer.nvidia.com/blog/optimizing-compute-shaders-for-l2-locality-using-thread-group-id-swizzling/
//!
//! A direct dispatch supplies its actual grid in two extra user-data words.
//! Zero words select the original IDs (including every indirect dispatch).
//! Groups are permuted in sixteen-column strips, including a partial final
//! strip. Z, threads within a group, wave membership and all memory operations
//! remain unchanged. No group, pixel, barrier or shader calculation is removed.
//! Only exact hashes explicitly named in DARNER_COMPUTE_TILE_SHADERS opt in.
//! The runtime also requires DARNER_COMPUTE_TILING_EXECUTE=1; toggling that
//! selector for an A/B run uses the same compiled shader in both phases.

use super::{bitcode::{Bin, V, pred}, shader::Shader};
use std::sync::OnceLock;

pub const USER_COMPUTE_GRID_X: u32 = 0x109;
pub const USER_COMPUTE_GRID_Y: u32 = 0x10a;
const WIDTH: u32 = 16;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn picks(text: &str) -> Vec<String> {
    text.split(',').map(str::trim)
        .filter(|v|v.len()==16 && v.bytes().all(|b|b.is_ascii_hexdigit()))
        .take(32).map(str::to_ascii_lowercase).collect()
}

pub(super) fn wanted() -> bool {
    #[cfg(test)]
    if let Some(on)=TEST_ON.get() {return on;}
    static PICKS: OnceLock<Vec<String>> = OnceLock::new();
    let picks=PICKS.get_or_init(||picks(&std::env::var("DARNER_COMPUTE_TILE_SHADERS").unwrap_or_default()));
    !picks.is_empty() && picks.contains(&super::lower::current_program())
}

/// The emitted arithmetic has no zero divisor, even in the original-ID mode.
/// Grid limits are D3D12's per-axis limits: flattening XY fits in u32. The
/// partial strip uses its actual width, so every logical group occurs once.
pub(super) fn remap(s: &mut Shader, raw: [V;3], grid: [V;2]) -> [V;3] {
    let c=s.entry;
    let [zero,one,width,last]=[0,1,WIDTH,65535].map(|n|s.m.i32(n));
    let mut valid=s.m.cmp(c,pred::IUGT,grid[0],width);
    let tall=s.m.cmp(c,pred::IUGT,grid[1],one);
    valid=s.m.bin(c,Bin::And,valid,tall);
    let mut safe=grid;
    for (i,g) in grid.into_iter().enumerate() {
        let bounded=s.m.cmp(c,pred::IULE,g,last);
        valid=s.m.bin(c,Bin::And,valid,bounded);
        let nonzero=s.m.cmp(c,pred::NE,g,zero);
        let within=s.m.bin(c,Bin::And,bounded,nonzero);
        safe[i]=s.m.select(c,within,g,one);
    }
    let row=s.m.bin(c,Bin::Mul,raw[1],safe[0]);
    let linear=s.m.bin(c,Bin::Add,row,raw[0]);
    let area=s.m.bin(c,Bin::Mul,width,safe[1]);
    let tile=s.m.bin(c,Bin::UDiv,linear,area);
    let first=s.m.bin(c,Bin::Mul,tile,width);
    let offset=s.m.bin(c,Bin::URem,linear,area);
    let left=s.m.bin(c,Bin::Sub,safe[0],first);
    let narrow=s.m.cmp(c,pred::IULT,left,width);
    let tail=s.m.select(c,narrow,left,width);
    let nonzero=s.m.cmp(c,pred::NE,tail,zero);
    let tail=s.m.select(c,nonzero,tail,one);
    let x=s.m.bin(c,Bin::URem,offset,tail);
    let x=s.m.bin(c,Bin::Add,first,x);
    let y=s.m.bin(c,Bin::UDiv,offset,tail);
    [s.m.select(c,valid,x,raw[0]),s.m.select(c,valid,y,raw[1]),raw[2]]
}

#[cfg(test)]
mod tests;
