//! Optional mesh-output variants with the original PSO already available.
//! DARNER_MESH_OUTPUT_BOUNDS names exact mesh hashes, empty by default.
//! The linked-only mode measures removal of pixel-unused interface fields;
//! DARNER_MESH_OUTPUT_DEFER=1 also retains outputs until their bounds are known.
//! Both variants are built at pipeline creation; MESH_OUTPUT_EXECUTE selects
//! the original or optional complete pipeline (including plan identity) at use.
//! Translation, binding-contract, validation
//! or PSO refusal retains the original pipeline, never a missing draw.
use super::{GraphicsState,Stage};
use std::sync::{OnceLock,atomic::{AtomicU64,Ordering::Relaxed}};
use darner_shader::emit::HostShader;
use windows::Win32::Graphics::Direct3D12::*;

struct Config {hashes:Vec<String>,deferred:bool}
fn hashes(text:&str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|s|s.len()==16 && s.bytes().all(|b|b.is_ascii_hexdigit()))
        .take(32).map(str::to_ascii_lowercase).collect()
}
fn config() -> &'static Config {
    static CONFIG:OnceLock<Config>=OnceLock::new();
    CONFIG.get_or_init(||Config {hashes:hashes(&std::env::var("DARNER_MESH_OUTPUT_BOUNDS").unwrap_or_default()),
        deferred:crate::asked_for!("DARNER_MESH_OUTPUT_DEFER")})
}

static LINKED:AtomicU64=AtomicU64::new(0);
static DEFERRED:AtomicU64=AtomicU64::new(0);
static REFUSED:AtomicU64=AtomicU64::new(0);
pub(crate) fn counts() -> (u64,u64,u64) {(LINKED.load(Relaxed),DEFERRED.load(Relaxed),REFUSED.load(Relaxed))}

fn same_bindings(a:&HostShader,b:&HostShader) -> bool {
    a.stage==b.stage && a.user_data==b.user_data && a.samplers==b.samplers && a.static_samplers==b.static_samplers
        && a.root_cbvs==b.root_cbvs && a.root_srvs==b.root_srvs && a.root_uavs==b.root_uavs
        && a.root_buffer_indices==b.root_buffer_indices && a.root_indexed_views==b.root_indexed_views
        && a.ray_queries==b.ray_queries
}

pub(super) fn build(root:&ID3D12RootSignature,root_blob:&[u8],stages:&[Stage],g:&GraphicsState,depth_bounds:bool)
    -> Option<(ID3D12PipelineState,&'static str)>
{
    let selected=config();let ms=stages.first()?;
    if !selected.hashes.iter().any(|h|h==&ms.shader.hash){return None;}
    let run=|| -> Result<_,String> {
        use crate::shader_cache::{linked_shader,MeshLink};
        let mut pixel=stages.get(1).map(|ps|linked_shader(&ps.shader.container,
            MeshLink::Pixel {masked:ps.shader.masked})).transpose()?;
        let pixel_code=pixel.as_ref().map(|p|p.dxil.as_slice());
        let link=if selected.deferred{MeshLink::MeshOutputs(pixel_code)}else{MeshLink::Mesh(pixel_code)};
        let mut mesh=linked_shader(&ms.shader.container,link)?;
        if !same_bindings(&mesh,&ms.translated().host)
            || pixel.as_ref().zip(stages.get(1)).is_some_and(|(new,old)|!same_bindings(new,&old.translated().host)) {
            return Err("mesh-output variant changed shader bindings".into());
        }
        // Validate even a cached variant before asking the driver for a PSO.
        // Missing diagnostics leave the established original available.
        let mut validator=darner_shader::emit::validator::Validator::load(
            darner_shader::emit::validator::Validator::default_path().as_deref()).map_err(|e|e.to_string())?;
        validator.validate(&mut mesh.dxil)?;
        if let Some(ps)=&mut pixel{validator.validate(&mut ps.dxil)?;}
        let bytecode=|b:&[u8]|D3D12_SHADER_BYTECODE {pShaderBytecode:b.as_ptr().cast(),BytecodeLength:b.len()};
        let ms=bytecode(&mesh.dxil);let ps=pixel.as_ref().map_or(D3D12_SHADER_BYTECODE::default(),|p|bytecode(&p.dxil));
        let label=if selected.deferred{"deferred outputs"}else{"linked outputs"};
        let state=g.describe();
        let name=super::super::library::name(label,root_blob,&[&mesh.dxil,pixel.as_ref().map_or(&[][..],|p|p.dxil.as_slice())],&state);
        let host=crate::host::host().ok_or("host device absent")?;
        let pso=super::mesh_pipeline(&host.device,root,ms,ps,g,depth_bounds,&name).map_err(|e|e.to_string())?;
        crate::host::name(&pso,||format!("{} {label}",stages[0].shader.hash));
        Ok((pso,label))
    };
    match run() {
        Ok(value)=>{
            if selected.deferred{DEFERRED.fetch_add(1,Relaxed);}else{LINKED.fetch_add(1,Relaxed);}
            tracing::info!(shader=%ms.shader.hash,mode=value.1,"mesh-output PSO ready; original bindings retained");
            Some(value)
        }
        Err(error)=>{
            if REFUSED.fetch_add(1,Relaxed)<8{tracing::warn!(shader=%ms.shader.hash,%error,"mesh-output variant refused; original PSO retained");}
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_is_exact_and_bounded() {
        assert_eq!(hashes("all,1234, 0123456789ABCDEF ,broken"),["0123456789abcdef"]);
        assert_eq!(hashes(&vec!["0123456789abcdef";40].join(",")).len(),32);
    }
    #[test]
    fn changed_root_bindings_cannot_reuse_the_original_signature() {
        let a=HostShader {stage:darner_shader::HwStage::Ms,dxil:vec![],user_data:vec![],samplers:vec![],static_samplers:vec![],
            root_cbvs:vec![],root_srvs:vec![],root_uavs:vec![],root_buffer_indices:vec![],root_indexed_views:vec![],ray_queries:Default::default()};
        let mut b=a.clone();b.dxil=vec![1];assert!(same_bindings(&a,&b));
        b.root_srvs.push(2);assert!(!same_bindings(&a,&b));b.root_srvs.clear();
        b.user_data.push(darner_shader::emit::UserData {index:0,slot:0,root:darner_shader::RootType::Constants,dword:0});
        assert!(!same_bindings(&a,&b));b.user_data.clear();
        b.root_buffer_indices.push(darner_shader::emit::RootBufferIndex {slot:1,writable:true});assert!(!same_bindings(&a,&b));
    }
}
