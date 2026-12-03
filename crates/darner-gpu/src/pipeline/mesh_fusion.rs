//! Optional mesh pipelines whose original root words live in immutable rows.
//! Built on the existing pipeline worker. The ordinary pipeline always remains
//! available: unsupported wave semantics, signature capacity, validation and
//! allocation failures all retain it. Fixed bindings keep their original root
//! indices. The legacy alternate root shrinks unused constants; the opt-in
//! shared root preserves their full widths and adds a draw-uniform selector.
//! A shared variant that cannot fit the64-DWORD budget retains ordinary work.
use super::*;
use std::collections::HashMap;
use std::sync::{Mutex,OnceLock};
use darner_shader::emit::{HostShader,mesh_fusion as emit};

pub(crate) struct Pipeline {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) rows: u32,
    pub(crate) prefix: u32,
    pub(crate) shared: Option<Shared>,
}

pub(crate) struct Shared {pub(crate) mode: u32, dummy: ID3D12Resource}

pub(crate) fn shared() -> bool {
    static ON: OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(||crate::indirect::fusion::on() && crate::asked_for!("DARNER_MESH_FUSION_SHARED"))
}

impl Shared {
    pub(crate) fn new(mode: u32) -> Option<Self> {
        // A zero-filled private SRV is valid before the first combined run.
        // The process-wide owner also protects draws after their Plan is gone.
        static DUMMY: OnceLock<Option<ID3D12Resource>>=OnceLock::new();
        let dummy=DUMMY.get_or_init(|| {
            let (buffer,mapped)=host()?.upload_buffer(65536)?;
            // SAFETY: this owned upload is initialized before publication and
            // never written again; 64KiB covers every bounded row/prefix load.
            unsafe {std::ptr::write_bytes(mapped,0,65536)};
            Some(buffer)
        }).as_ref()?.clone();
        Some(Self {mode,dummy})
    }
}

impl Pipeline {
    pub(crate) fn ordinary(&self, list: &ID3D12GraphicsCommandList) {
        let Some(shared)=&self.shared else {return;};
        // SAFETY: caller bound this root signature on an open list. The dummy
        // upload has a process-lifetime owner and is permanently readable.
        unsafe {
            let gpu=shared.dummy.GetGPUVirtualAddress();
            list.SetGraphicsRootShaderResourceView(self.rows,gpu);
            list.SetGraphicsRootShaderResourceView(self.prefix,gpu);
            list.SetGraphicsRoot32BitConstant(shared.mode,0,0);
        }
    }
}

pub(super) struct Parameters {
    pub(super) native: Vec<D3D12_ROOT_PARAMETER1>,
    offsets: Vec<Option<(u32,u32)>>,
    pub(super) rows: u32,
    pub(super) prefix: u32,
    pub(super) mode: Option<u32>,
}

pub(super) fn parameters(original: &[D3D12_ROOT_PARAMETER1]) -> Option<Parameters> {
    parameters_for(original,false)
}

pub(super) fn parameters_for(original: &[D3D12_ROOT_PARAMETER1], shared: bool) -> Option<Parameters> {
    if original.is_empty() || original.len()>62 {return None;}
    if shared && original.iter().any(|p| {
        // SAFETY: the caller supplied correctly tagged original parameters.
        unsafe {match p.ParameterType {
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS=>p.Anonymous.Constants.ShaderRegister==u32::from(emit::MODE_SLOT)
                && p.Anonymous.Constants.RegisterSpace==emit::MODE_SPACE,
            D3D12_ROOT_PARAMETER_TYPE_CBV=>p.Anonymous.Descriptor.ShaderRegister==u32::from(emit::MODE_SLOT)
                && p.Anonymous.Descriptor.RegisterSpace==emit::MODE_SPACE,
            D3D12_ROOT_PARAMETER_TYPE_SRV=>[u32::from(emit::ROWS_SLOT),u32::from(emit::PREFIX_SLOT)].contains(&p.Anonymous.Descriptor.ShaderRegister)
                && p.Anonymous.Descriptor.RegisterSpace==ROOT_CBV_SPACE,
            _=>false,
        }}
    }) {return None;}
    let mut native=original.to_vec();
    let mut offsets=Vec::with_capacity(original.len());
    let mut words=0u32;
    let mut cost=4u32+u32::from(shared);
    for p in &mut native {
        match p.ParameterType {
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS=>{
                // SAFETY: the pipeline builder supplies the matching union tag.
                let n=unsafe {p.Anonymous.Constants.Num32BitValues};
                let at=words;words=words.checked_add(n)?;
                if n==0 || words>64 {return None;}
                offsets.push(Some((at,n)));cost+=if shared {n}else{1};
                if !shared {p.Anonymous.Constants.Num32BitValues=1;}
            }
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE=>{offsets.push(None);cost+=1;}
            D3D12_ROOT_PARAMETER_TYPE_CBV|D3D12_ROOT_PARAMETER_TYPE_SRV|D3D12_ROOT_PARAMETER_TYPE_UAV=>{offsets.push(None);cost+=2;}
            _=>return None,
        }
    }
    if words==0 || cost>64 {return None;}
    let rows=native.len() as u32;
    for (slot,visibility) in [(emit::ROWS_SLOT,D3D12_SHADER_VISIBILITY_ALL),(emit::PREFIX_SLOT,D3D12_SHADER_VISIBILITY_MESH)] {
        native.push(D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous:D3D12_ROOT_PARAMETER1_0 {Descriptor:D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister:u32::from(slot),RegisterSpace:ROOT_CBV_SPACE,Flags:D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE}},
            ShaderVisibility:visibility});
    }
    let mode=shared.then(|| {
        let at=native.len() as u32;
        native.push(D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous:D3D12_ROOT_PARAMETER1_0 {Constants:D3D12_ROOT_CONSTANTS {
                ShaderRegister:u32::from(emit::MODE_SLOT),RegisterSpace:emit::MODE_SPACE,Num32BitValues:1}},
            ShaderVisibility:D3D12_SHADER_VISIBILITY_ALL});
        at
    });
    Some(Parameters {native,offsets,rows,prefix:rows+1,mode})
}

fn layout(stage: &Stage, params: &Parameters) -> Option<emit::Layout> {
    let user=match stage.user_data {
        Some((param,n))=>{
            let pair=params.offsets.get(param as usize).copied().flatten()?;
            if pair.1!=n {return None;}
            Some(pair)
        }
        None=>None,
    };
    let mut buffers=Vec::new();
    for (bindings,writable) in [(&stage.root_srvs,false),(&stage.root_uavs,true)] {
        for binding in bindings.iter().filter(|b|b.indexed) {
            let (at,n)=params.offsets.get(binding.param as usize).copied().flatten()?;
            if n!=1 {return None;}
            buffers.push((darner_shader::emit::RootBufferIndex {slot:binding.slot,writable},at));
        }
    }
    Some(emit::Layout {user,buffers})
}

type Cached = Result<Arc<HostShader>,String>;
static SHADERS: OnceLock<Mutex<HashMap<[u8;32],Cached>>> = OnceLock::new();

fn translate(stage: &Stage, layout: &emit::Layout, pixel: Option<&[u8]>, shared: bool) -> Cached {
    let source=&stage.shader.container;
    let is_pixel=stage.translated().host.stage==darner_shader::HwStage::Ps;
    let mut key=blake3::Hasher::new();
    key.update(blake3::hash(source).as_bytes());key.update(&[u8::from(is_pixel),u8::from(stage.shader.masked),u8::from(shared)]);
    key.update(&layout.user.map_or([u32::MAX,0],|(a,n)|[a,n]).into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>());
    key.update(&(layout.buffers.len() as u32).to_le_bytes());
    for (b,at) in &layout.buffers {key.update(&[b.slot,u8::from(b.writable)]);key.update(&at.to_le_bytes());}
    key.update(&[u8::from(pixel.is_some())]);
    if let Some(pixel)=pixel {key.update(blake3::hash(pixel).as_bytes());}
    let key=*key.finalize().as_bytes();
    let cache=SHADERS.get_or_init(||Mutex::new(HashMap::new()));
    if let Some(found)=cache.lock().unwrap_or_else(|e|e.into_inner()).get(&key) {return found.clone();}
    let result=(||{
        let mut shader=if is_pixel {
            let translate=||if shared {emit::pixel_shared(source,layout)} else {emit::pixel(source,layout)};
            if stage.shader.masked {darner_shader::emit::with_pixel_mask(translate)} else {translate()}
        } else if shared {emit::mesh_shared(source,layout,pixel)} else {emit::mesh(source,layout,pixel)}.map_err(|e|e.to_string())?;
        let ordinary=&stage.translated().host;
        if shared && ordinary.root_cbvs.contains(&emit::MODE_SLOT) {return Err("shared fusion mode binding collision".into());}
        let cbvs:Vec<_>=shader.root_cbvs.iter().copied().filter(|slot|!shared || *slot!=emit::MODE_SLOT).collect();
        if shader.user_data!=ordinary.user_data || shader.root_buffer_indices!=ordinary.root_buffer_indices
            || cbvs!=ordinary.root_cbvs || shader.root_uavs!=ordinary.root_uavs
            || shader.static_samplers!=ordinary.static_samplers
        {return Err("fusion translation changed the original binding metadata".into());}
        let mut actual:Vec<_>=shader.root_srvs.iter().copied().filter(|s|*s!=emit::ROWS_SLOT && *s!=emit::PREFIX_SLOT).collect();
        let mut expected=ordinary.root_srvs.clone();actual.sort_unstable();expected.sort_unstable();
        if actual!=expected {return Err("fusion translation changed a fixed root SRV".into());}
        let mut validator=darner_shader::emit::validator::Validator::load(
            darner_shader::emit::validator::Validator::default_path().as_deref()).map_err(|e|e.to_string())?;
        validator.validate(&mut shader.dxil).map_err(|e|e.to_string())?;
        Ok(Arc::new(shader))
    })();
    cache.lock().unwrap_or_else(|e|e.into_inner()).insert(key,result.clone());
    result
}

pub(crate) fn build(params: &[D3D12_ROOT_PARAMETER1], samplers: &[D3D12_STATIC_SAMPLER_DESC], stages: &[Stage],
    g: &GraphicsState, depth_bounds: bool) -> Option<Arc<Pipeline>> {
    if !crate::indirect::fusion::on() {return None;}
    let outcome=(||->Result<_,String>{
        let shared=shared();
        let params=if shared {parameters_for(params,true)} else {parameters(params)}.ok_or("fusion root layout capacity")?;
        let mesh=stages.first().filter(|s|s.translated().host.stage==darner_shader::HwStage::Ms).ok_or("fusion needs mesh first")?;
        if stages.len()>2 || stages.get(1).is_some_and(|s|s.translated().host.stage!=darner_shader::HwStage::Ps) {
            return Err("fusion stage combination".into());
        }
        let pixel=stages.get(1).map(|s| {
            let layout=layout(s,&params).ok_or("fusion pixel root layout")?;
            translate(s,&layout,None,shared)
        }).transpose()?;
        let mesh=translate(mesh,&layout(mesh,&params).ok_or("fusion mesh root layout")?,pixel.as_ref().map(|s|s.dxil.as_slice()),shared)?;
        let host=host().ok_or("no device")?;
        let (root,blob)=root_signature(&host.device,&params.native,samplers,false).map_err(|e|e.to_string())?;
        let pixel_bytes=pixel.as_ref().map_or(&[][..],|s|s.dxil.as_slice());
        let bytecode=|bytes:&[u8]|if bytes.is_empty() {D3D12_SHADER_BYTECODE::default()} else {
            D3D12_SHADER_BYTECODE {pShaderBytecode:bytes.as_ptr().cast(),BytecodeLength:bytes.len()}
        };
        let name=super::super::library::name("ordered mesh fusion",&blob,&[&mesh.dxil,pixel_bytes],&g.describe());
        let pso=mesh_pipeline(&host.device,&root,bytecode(&mesh.dxil),bytecode(pixel_bytes),g,depth_bounds,&name).map_err(|e|e.to_string())?;
        crate::host::name(&pso,||name);
        let shared=params.mode.map(|mode|Shared::new(mode).ok_or("shared fusion dummy allocation")).transpose()?;
        Ok(Arc::new(Pipeline {root,pso,rows:params.rows,prefix:params.prefix,shared}))
    })();
    match outcome {
        Ok(pipeline)=>{tracing::debug!("ordered mesh fusion pipeline ready");Some(pipeline)}
        Err(reason)=>{
            static SEEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
            if SEEN.get_or_init(||Mutex::new(Default::default())).lock().unwrap_or_else(|e|e.into_inner()).insert(reason.clone()) {
                tracing::info!(%reason,"mesh fusion variant unavailable; original pipeline retained");
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn words(n:u32,visibility:D3D12_SHADER_VISIBILITY)->D3D12_ROOT_PARAMETER1 {
        D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous:D3D12_ROOT_PARAMETER1_0 {Constants:D3D12_ROOT_CONSTANTS {Num32BitValues:n,..Default::default()}},
            ShaderVisibility:visibility}
    }
    #[test]
    fn offsets_use_original_widths_while_fixed_parameters_keep_their_indices() {
        let fixed=D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_SRV,ShaderVisibility:D3D12_SHADER_VISIBILITY_MESH,..Default::default()};
        let input=[words(16,D3D12_SHADER_VISIBILITY_MESH),fixed,words(1,D3D12_SHADER_VISIBILITY_MESH),words(16,D3D12_SHADER_VISIBILITY_PIXEL)];
        let p=parameters(&input).unwrap();
        assert_eq!(p.offsets,vec![Some((0,16)),None,Some((16,1)),Some((17,16))]);
        assert_eq!((p.rows,p.prefix),(4,5));
        assert_eq!(p.native[1].ParameterType,fixed.ParameterType);
        // SAFETY: these parameters have the constant tag in both arrays.
        unsafe {assert_eq!(input[0].Anonymous.Constants.Num32BitValues,16);assert_eq!(p.native[0].Anonymous.Constants.Num32BitValues,1);}
        assert!(parameters(&[words(65,D3D12_SHADER_VISIBILITY_ALL)]).is_none());
        assert!(parameters(&vec![fixed;31]).is_none());
    }

    #[test]
    fn shared_parameters_keep_full_widths_and_refuse_a_root_cost_above_sixty_four() {
        let srv=D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_SRV,..Default::default()};
        let table=D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,..Default::default()};
        let params=parameters_for(&[words(56,D3D12_SHADER_VISIBILITY_ALL),srv,table],true).unwrap();
        // SAFETY: these three parameters are created with the constant tag.
        unsafe {
            assert_eq!(params.native[0].Anonymous.Constants.Num32BitValues,56);
            let mode=params.native[params.mode.unwrap() as usize].Anonymous.Constants;
            assert_eq!((mode.ShaderRegister,mode.RegisterSpace,mode.Num32BitValues),(u32::from(emit::MODE_SLOT),emit::MODE_SPACE,1));
        }
        assert_eq!((params.rows,params.prefix,params.mode),(3,4,Some(5)));
        assert!(parameters_for(&[words(57,D3D12_SHADER_VISIBILITY_ALL),srv,table],true).is_none());
        assert!(parameters_for(&[words(64,D3D12_SHADER_VISIBILITY_ALL)],true).is_none());
        assert!(parameters(&[words(64,D3D12_SHADER_VISIBILITY_ALL)]).is_some());
        let collision=D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous:D3D12_ROOT_PARAMETER1_0 {Descriptor:D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister:u32::from(emit::MODE_SLOT),RegisterSpace:emit::MODE_SPACE,..Default::default()}},..Default::default()};
        assert!(parameters_for(&[words(1,D3D12_SHADER_VISIBILITY_ALL),collision],true).is_none());
    }
}
