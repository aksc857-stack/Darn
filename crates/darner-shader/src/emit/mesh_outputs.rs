//! Explicit deferred mesh-output variant. Every real output is retained at its
//! original index, including holes and references to vertices another lane wrote.
//! Only the unused tail of the old maximum allocation can disappear; this is
//! not a guess about native M0 counts or a geometry-quality setting.
//!
//! Native allocations occur in one lane and need not dominate all exports.
//! Instead, keep each lane's last output values in SSA, converge all exits,
//! reduce bounds covering the actual writes, then publish them after one
//! SetMeshOutputCounts call. Two uniform group barriers belong to that common
//! exit. Existing shared memory, group barriers, loops, UAVs and fusion refuse
//! the variant. Callers must retain the original pipeline on refusal.
//! https://microsoft.github.io/DirectX-Specs/d3d/MeshShader.html#setmeshoutputcounts
use super::{HostShader,shader::Shader};
use crate::{HwStage,ShaderError};

thread_local! {static ENABLED:std::cell::Cell<bool>=const {std::cell::Cell::new(false)};}
pub(super) fn enabled() -> bool {ENABLED.get()}

fn scoped<T>(run:impl FnOnce()->T) -> T {
    struct Reset(bool);
    impl Drop for Reset {fn drop(&mut self){ENABLED.set(self.0);}}
    let _reset=Reset(ENABLED.replace(true));
    run()
}

pub fn mesh(source:&[u8],pixel:Option<&[u8]>) -> Result<HostShader,ShaderError> {
    let shader=scoped(||super::link_mesh(source,pixel))?;
    if shader.stage!=HwStage::Ms {return Err(refuse("deferred outputs require a mesh shader"));}
    Ok(shader)
}

pub(super) fn refuse(what:&'static str) -> ShaderError {ShaderError::Unsupported {offset:0,what}}

pub(super) fn finish(shader:&mut Shader,flat:super::bitcode::V) -> Result<(),ShaderError> {
    if !enabled() || shader.mesh.is_none(){return Ok(());}
    if shader.lds_dwords!=0 || shader.fusion.is_some() || shader.has_heap_uav || !shader.root_uavs.is_empty() {
        return Err(refuse("deferred mesh outputs require no shared memory, UAVs or fusion"));
    }
    super::bitcode::mesh_outputs::defer(shader,flat).map_err(refuse)
}

#[cfg(all(test,windows))]
mod tests;
