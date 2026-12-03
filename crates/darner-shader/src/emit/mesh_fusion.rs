//! Explicit mesh/pixel variants for an ordered concatenation of mesh groups.
//! The runtime supplies the original bounded root rows and a GPU-produced
//! prefix table. A mesh group recovers its original draw and GroupID; a flat
//! primitive attribute carries the same row to its pixels, including helpers.
//! No geometry, output maximum or original attribute is dropped to fit this
//! transport. Unsupported semantics refuse the variant, leaving the original.
//!
//! This is an explicit translation API, not an environment-wide shader rewrite.
//! Pixel heap handles become nonuniform. Pixel wave operations are refused,
//! except the lowerer's generated ballot used only to test a lane of the same
//! quad. UAV and ray-query variants are initially refused in both stages.
use super::{HostShader, RootBufferIndex, bitcode::{Attr, Bin, V, pred}, container::SigElement, shader::Shader};
use crate::{HwStage, ShaderError};

pub const ROWS_SLOT: u8 = 248;
pub const PREFIX_SLOT: u8 = 249;
pub const ROW_STRIDE: u32 = 288;
pub const PREFIX_AT: u32 = 64;
/// Private draw-uniform selector for the shared ordinary/fused variant.
pub const MODE_SPACE: u32 = super::shader::ROOT_CBV_SPACE;
pub const MODE_SLOT: u8 = 250;
const SEMANTIC: &str = "DARNER_DRAW_ROW";

mod shared;

/// Offsets in the ORIGINAL flattened root-constant row, in dwords. Fixed root
/// bindings remain fixed; only constants and bounded buffer indices move here.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    /// (first word, number of words) of this stage's user-data block.
    pub user: Option<(u32,u32)>,
    /// Each stage-local bounded buffer index and its word in the shared row.
    pub buffers: Vec<(RootBufferIndex,u32)>,
}

impl Layout {
    fn check(&self) -> Result<(),ShaderError> {
        let mut used=0u64;
        if let Some((first,count))=self.user {
            if count==0 || first.checked_add(count).is_none_or(|end|end>64) {return Err(refuse("fusion user words outside the root row"));}
            for word in first..first+count {used|=1u64<<word;}
        }
        for (i,(binding,word)) in self.buffers.iter().enumerate() {
            if binding.slot>=64 || *word>=64 || used&(1u64<<word)!=0 || self.buffers[..i].iter().any(|(b,_)|b==binding) {
                return Err(refuse("fusion buffer index outside or overlapping the root row"));
            }
            used|=1u64<<word;
        }
        Ok(())
    }
}

fn refuse(what: &'static str) -> ShaderError { ShaderError::Unsupported {offset:0,what} }

thread_local! {
    static LAYOUT: std::cell::RefCell<Option<Layout>> = const { std::cell::RefCell::new(None) };
    static SHARED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn scoped<T>(layout: &Layout, run: impl FnOnce()->Result<T,ShaderError>) -> Result<T,ShaderError> {
    layout.check()?;
    struct Restore(Option<Layout>);
    impl Drop for Restore {fn drop(&mut self){LAYOUT.set(self.0.take());}}
    let _restore=Restore(LAYOUT.replace(Some(layout.clone())));
    run()
}

/// Translate a pixel variant before its matching mesh variant. Refusal must
/// retain the ordinary pipeline; never substitute a zero or missing shader.
pub fn pixel(source: &[u8], layout: &Layout) -> Result<HostShader,ShaderError> {
    let shader=scoped(layout,||super::link_pixel(source))?;
    if shader.stage!=HwStage::Ps {return Err(refuse("fusion pixel variant requires a pixel program"));}
    Ok(shader)
}

/// Link to the fused pixel variant (or no pixel shader for a depth-only pass).
pub fn mesh(source: &[u8], layout: &Layout, pixel: Option<&[u8]>) -> Result<HostShader,ShaderError> {
    let shader=scoped(layout,||super::link_mesh(source,pixel))?;
    if shader.stage!=HwStage::Ms {return Err(refuse("fusion mesh variant requires a mesh program"));}
    Ok(shader)
}

fn scoped_shared<T>(run: impl FnOnce()->Result<T,ShaderError>) -> Result<T,ShaderError> {
    struct Restore(bool);
    impl Drop for Restore {fn drop(&mut self){SHARED.set(self.0);}}
    let _restore=Restore(SHARED.replace(true));
    run()
}

/// One PSO can select original constants or per-draw rows using b250,space1.
/// This preserves the ordinary signature's complete constant widths. Pixel
/// heap handles conservatively retain the fused variant's nonuniform flag;
/// a performance benefit from the shared variant must be measured.
pub fn pixel_shared(source: &[u8], layout: &Layout) -> Result<HostShader,ShaderError> {
    scoped_shared(||pixel(source,layout))
}

pub fn mesh_shared(source: &[u8], layout: &Layout, pixel: Option<&[u8]>) -> Result<HostShader,ShaderError> {
    scoped_shared(||mesh(source,layout,pixel))
}

pub(super) struct State {
    layout: Layout,
    pub row: V,
    pub group: Option<[V;3]>,
    pub shared: bool,
    words: [Option<V>;64],
    pub primitive: Option<u32>,
    pub quad_scope: bool,
    wave_ops: Vec<V>,
    refused: Option<&'static str>,
}

fn element(row: u32) -> SigElement {
    SigElement {name:SEMANTIC.into(),index:0,kind:0,comp:5,interp:1,row:Some(row),col:0,cols:1,usage:1,half:false}
}

/// Reads are in the entry block and their handles are fixed root SRVs. The
/// prefix producer owns the row/group bounds; loads here are bounded even at
/// the terminal step of the branchless binary search.
fn load(s: &mut Shader, slot: u8, offset: V) -> V {
    let h=s.root_srv_handle(slot);
    let ty=s.m.named_struct("dx.types.ResRet.i32",vec![s.t.i32;5]);
    let args=[h,offset,s.m.undef(s.t.i32),s.m.i8(1),s.m.i32(4)];
    let r=s.op(s.entry,"rawBufferLoad.i32",Attr::ReadOnly,ty,139,&args);
    s.m.extract(s.entry,r,0)
}

pub(super) fn prepare(s: &mut Shader) -> Result<(),ShaderError> {
    let Some(layout)=LAYOUT.with_borrow(Clone::clone) else {return Ok(())};
    if SHARED.get() {return shared::prepare(s,layout);}
    prepare_fused(s,layout)
}

fn prepare_fused(s: &mut Shader, layout: Layout) -> Result<(),ShaderError> {
    if !s.pixel && s.mesh.is_none() {return Err(refuse("fusion only supports mesh and pixel programs"));}
    let elements=if s.pixel {&s.inputs}else{&s.prims};
    if elements.iter().any(|e|e.name.eq_ignore_ascii_case(SEMANTIC)) {return Err(refuse("fusion row semantic collides with original interface"));}
    let next=elements.iter().filter_map(|e|e.row).max().map_or(0,|n|n+1);
    if next>=32 {return Err(refuse("fusion row would exceed the signature row limit"));}
    let entry=s.entry;
    let zero=s.m.i32(0);
    let (row,group,primitive)=if s.pixel {
        let id=s.inputs.len() as u32;
        s.inputs.push(element(next));
        let args=[s.m.i32(id),zero,s.m.i8(0),s.m.undef(s.t.i32)];
        let row=s.op(entry,"loadInput.i32",Attr::ReadNone,s.t.i32,4,&args);
        (row,None,None)
    } else {
        let id=s.prims.len() as u32;
        s.prims.push(element(next));
        let group=s.op(entry,"groupId.i32",Attr::ReadNone,s.t.i32,94,&[zero]);
        let at=s.m.i32(20);
        let count=load(s,PREFIX_SLOT,at);
        let limit=s.m.i32(128);
        let count=s.op(entry,"binary.i32",Attr::ReadNone,s.t.i32,40,&[count,limit]);
        let one=s.m.i32(1);
        let count=s.op(entry,"binary.i32",Attr::ReadNone,s.t.i32,39,&[count,one]);
        let last=s.m.bin(entry,Bin::Sub,count,one);
        let (mut lo,mut hi)=(zero,count);
        let (four,two,prefix)=(s.m.i32(4),s.m.i32(2),s.m.i32(PREFIX_AT));
        for _ in 0..8 {
            let sum=s.m.bin(entry,Bin::Add,lo,hi);
            let mid=s.m.bin(entry,Bin::UDiv,sum,two);
            let bounded=s.op(entry,"binary.i32",Attr::ReadNone,s.t.i32,40,&[mid,last]);
            let bytes=s.m.bin(entry,Bin::Mul,bounded,four);
            let at=s.m.bin(entry,Bin::Add,bytes,prefix);
            let end=load(s,PREFIX_SLOT,at);
            let left=s.m.cmp(entry,pred::IULT,group,end);
            let active=s.m.cmp(entry,pred::IULT,lo,hi);
            let next=s.m.bin(entry,Bin::Add,mid,one);
            let next_lo=s.m.select(entry,left,lo,next);
            let next_hi=s.m.select(entry,left,mid,hi);
            lo=s.m.select(entry,active,next_lo,lo);
            hi=s.m.select(entry,active,next_hi,hi);
        }
        let row=s.op(entry,"binary.i32",Attr::ReadNone,s.t.i32,40,&[lo,last]);
        let nonzero=s.m.cmp(entry,pred::NE,row,zero);
        let before=s.m.bin(entry,Bin::Sub,row,one);
        let before=s.m.select(entry,nonzero,before,zero);
        let bytes=s.m.bin(entry,Bin::Mul,before,four);
        let at=s.m.bin(entry,Bin::Add,bytes,prefix);
        let end=load(s,PREFIX_SLOT,at);
        let start=s.m.select(entry,nonzero,end,zero);
        let group=s.m.bin(entry,Bin::Sub,group,start);
        (row,Some([group,zero,zero]),Some(id))
    };
    s.fusion=Some(State {layout,row,group,shared:false,words:[None;64],primitive,quad_scope:false,wave_ops:Vec::new(),refused:None});
    Ok(())
}

pub(super) fn word(s: &mut Shader, offset: Option<u32>) -> V {
    let Some(offset)=offset.filter(|n|*n<64) else {
        s.fusion.as_mut().expect("fusion context").refused=Some("fusion layout does not cover a shader root word");
        return s.m.i32(0);
    };
    if let Some(value)=s.fusion.as_ref().expect("fusion context").words[offset as usize] {return value;}
    let row=s.fusion.as_ref().expect("fusion context").row;
    let stride=s.m.i32(ROW_STRIDE);
    let base=s.m.bin(s.entry,Bin::Mul,row,stride);
    let offset=s.m.i32(offset*4);
    let at=s.m.bin(s.entry,Bin::Add,base,offset);
    load(s,ROWS_SLOT,at)
}

pub(super) fn user(s: &mut Shader, index: u32) -> Option<V> {
    let state=s.fusion.as_ref()?;
    let offset=state.layout.user.and_then(|(first,count)|(index<count).then_some(first+index));
    Some(word(s,offset))
}

pub(super) fn buffer(s: &mut Shader, binding: RootBufferIndex) -> Option<V> {
    let state=s.fusion.as_ref()?;
    let offset=state.layout.buffers.iter().find_map(|(b,word)|(*b==binding).then_some(*word));
    Some(word(s,offset))
}

pub(super) fn shared(s: &Shader) -> bool {s.fusion.as_ref().is_some_and(|state|state.shared)}

pub(super) fn native_cbv(s: &mut Shader, slot: u8) {
    if slot==MODE_SLOT && let Some(state)=s.fusion.as_mut() && state.shared {
        state.refused=Some("shared fusion mode collides with a native root CBV");
    }
}

pub(super) fn observe(s: &mut Shader, name: &str, value: V) {
    if s.pixel && name.starts_with("wave") && let Some(state)=&mut s.fusion && !state.quad_scope {
        state.wave_ops.push(value);
    }
}

pub(super) fn check(s: &Shader) -> Result<(),ShaderError> {
    let Some(state)=&s.fusion else {return Ok(())};
    if let Some(why)=state.refused {return Err(refuse(why));}
    if !state.wave_ops.is_empty() && s.m.any_required(&state.wave_ops) {
        return Err(refuse("fusion pixel program contains a live wave operation across logical draws"));
    }
    if !s.root_uavs.is_empty() || s.has_heap_uav || !s.root_tlas.is_empty() {
        return Err(refuse("fusion prototype retains ordinary UAV and ray-query programs"));
    }
    if let Some(mesh)=s.mesh {
        if super::container::mesh_output_bytes(&s.outputs,&s.prims,mesh.max_vertices,mesh.max_primitives)>super::container::MESH_OUTPUT_LIMIT {
            return Err(refuse("fusion primitive row exceeds mesh output storage"));
        }
        let rows=|elements:&[SigElement]|elements.iter().filter_map(|e|e.row).max().map_or(0,|r|r+1);
        if rows(&s.outputs)+rows(&s.prims)>32 {return Err(refuse("fusion primitive row exceeds combined mesh signature rows"));}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Container, FourCC, NativeProgram, RootType, native::{RootParam,StageIo}};

    fn pixel_words() -> Result<HostShader,ShaderError> {
        let words=[0x7E00_0200u32,0x7E02_0201,0x7E04_0202,0x7E06_0203,
            0xF800_180F,0x0302_0100,0xBF81_0000];
        let native=NativeProgram {stage:HwStage::Ps,wave64:false,vgprs:4,
            layout:vec![RootParam {root:RootType::Constants,table_offset_dwords:0,sgprs:4,base_register:0,user_data:0,slot:0}],
            used:vec![],io:StageIo::Ps {inputs:vec![],input_addr:0,db_shader_control:0,patches:vec![]},
            code:words.iter().flat_map(|w|w.to_le_bytes()).collect()};
        let output=SigElement {name:"SV_Target".into(),index:0,kind:16,comp:9,interp:0,row:Some(0),col:0,cols:4,usage:15,half:false};
        let signature=super::super::container::signature(&[output],false);
        let bytes=crate::dxbc::build(&[(FourCC::OSG1,&signature)]);
        let container=Container::parse(&bytes)?;
        let p=crate::ir::build(&native.patched_code(),native.wave64,native.vgprs)?;
        let st=crate::structure::structure(&p)?;
        let res=crate::resource::track(&p,&native.layout,native.stage,Some(&st))?;
        let io=crate::io::raise(&p,&native)?;
        super::super::emit(&container,&native,&p,&st,&io,&res)
    }

    #[test]
    fn layout_rejects_missing_capacity_overlap_and_duplicate_bindings() {
        let srv=RootBufferIndex {slot:2,writable:false};
        assert!(Layout {user:Some((2,60)),buffers:vec![(srv,63)]}.check().is_ok());
        for l in [Layout {user:Some((63,2)),buffers:vec![]},Layout {user:Some((0,0)),buffers:vec![]},
            Layout {user:Some((0,4)),buffers:vec![(srv,3)]},Layout {user:None,buffers:vec![(srv,64)]},
            Layout {user:None,buffers:vec![(srv,0),(srv,1)]}] {assert!(l.check().is_err());}
    }

    #[test]
    fn scoped_layout_is_restored_after_failure_and_nested_translation() {
        assert!(LAYOUT.with_borrow(|l|l.is_none()));
        let outer=Layout {user:Some((0,4)),buffers:vec![]};
        let inner=Layout {user:Some((4,4)),buffers:vec![]};
        let result: Result<(),_>=scoped(&outer,||{
            let _: Result<(),_>=scoped(&inner,||Err(refuse("synthetic refusal")));
            assert_eq!(LAYOUT.with_borrow(|l|l.as_ref().unwrap().user),outer.user);
            Err(refuse("synthetic outer refusal"))
        });
        assert!(result.is_err());assert!(LAYOUT.with_borrow(|l|l.is_none()));
    }

    #[test]
    fn native_pixel_roots_move_to_rows_and_unscoped_translation_stays_identical() {
        let before=pixel_words().unwrap();
        let fused=scoped(&Layout {user:Some((16,4)),buffers:vec![]},pixel_words).unwrap();
        assert_eq!(fused.user_data,before.user_data);
        assert!(fused.root_srvs.contains(&ROWS_SLOT));
        assert!(!before.root_srvs.contains(&ROWS_SLOT));
        let c=Container::parse(&fused.dxil).unwrap();
        let inputs=super::super::signature(c.part(FourCC::ISG1).unwrap().data).unwrap();
        assert!(inputs.iter().any(|i|i.name==SEMANTIC && i.comp==5 && i.cols==1));
        assert_eq!(pixel_words().unwrap(),before,"explicit variants must not contaminate ordinary translation");
        assert!(scoped(&Layout::default(),pixel_words).is_err(),"missing original root words must refuse the variant");
    }

    #[test]
    fn shared_pixel_keeps_original_constants_and_restores_translation_scope() {
        let before=pixel_words().unwrap();
        let shader=scoped_shared(||scoped(&Layout {user:Some((16,4)),buffers:vec![]},pixel_words)).unwrap();
        assert_eq!(shader.user_data,before.user_data);
        assert!(shader.root_cbvs.contains(&MODE_SLOT));
        assert!(shader.root_srvs.contains(&ROWS_SLOT));
        assert!(!SHARED.get());
        assert_eq!(pixel_words().unwrap(),before);
        let _:Result<(),_>=scoped_shared(||Err(refuse("synthetic failure")));
        assert!(!SHARED.get());
    }

    #[test]
    fn shared_mode_refuses_native_cbv_collision() {
        scoped_shared(||scoped(&Layout::default(),||{
            let mut s=Shader::new(true);prepare(&mut s)?;
            s.root_cbv_handle(MODE_SLOT);
            assert!(check(&s).is_err());
            Ok(())
        })).unwrap();
    }

    #[test]
    fn wave_semantics_are_refused_except_for_the_explicit_quad_guard_scope() {
        scoped(&Layout::default(),||{
            let mut s=Shader::new(true);prepare(&mut s)?;
            let lane=s.op(s.entry,"waveGetLaneIndex",Attr::ReadOnly,s.t.i32,111,&[]);
            assert!(check(&s).is_ok(),"an unused wave instruction affects no result");
            let args=[s.m.i32(0),s.m.i32(0),s.m.i8(0),lane];
            s.op(s.entry,"storeOutput.i32",Attr::NoUnwind,s.t.void,5,&args);
            assert!(check(&s).is_err(),"a live native lane index may change with fused draws");
            let mut s=Shader::new(true);prepare(&mut s)?;
            s.fusion.as_mut().unwrap().quad_scope=true;
            let lane=s.op(s.entry,"waveGetLaneIndex",Attr::ReadOnly,s.t.i32,111,&[]);
            s.fusion.as_mut().unwrap().quad_scope=false;
            let args=[s.m.i32(0),s.m.i32(0),s.m.i8(0),lane];
            s.op(s.entry,"storeOutput.i32",Attr::NoUnwind,s.t.void,5,&args);
            assert!(check(&s).is_ok());
            let other=s.op(s.entry,"waveReadLaneFirst.i32",Attr::NoUnwind,s.t.i32,118,&[lane]);
            let args=[s.m.i32(0),s.m.i32(0),s.m.i8(1),other];
            s.op(s.entry,"storeOutput.i32",Attr::NoUnwind,s.t.void,5,&args);
            assert!(check(&s).is_err(),"an earlier quad allowance must not hide a later cross-draw read");
            Ok(())
        }).unwrap();
    }

    fn buffer_pixel() -> Vec<u8> {
        buffer_pixel_shader().dxil
    }

    fn buffer_pixel_shader() -> HostShader {
        scoped(&Layout {user:None,buffers:vec![(RootBufferIndex {slot:2,writable:false},63)]},||{
            struct Reset(Option<bool>);
            impl Drop for Reset {fn drop(&mut self){super::super::shader::ROOT_BUFFER_INDICES_HERE.set(self.0);}}
            let _reset=Reset(super::super::shader::ROOT_BUFFER_INDICES_HERE.replace(Some(true)));
            let mut s=Shader::new(true);prepare(&mut s)?;
            let h=s.root_srv_handle(2);
            assert_eq!(s.nonuniform_handles,1,"per-draw heap index must be nonuniform in fused pixels");
            let args=[h,s.m.i32(0),s.m.undef(s.t.i32),s.m.i8(15),s.m.i32(4)];
            let value=s.op(s.entry,"rawBufferLoad.f32",Attr::ReadOnly,s.t.res_ret,139,&args);
            s.outputs.push(SigElement {name:"SV_Target".into(),index:0,kind:16,comp:9,interp:0,row:Some(0),col:0,cols:4,usage:15,half:false});
            for col in 0..4 {
                let word=s.m.extract(s.entry,value,u32::from(col));
                let args=[s.m.i32(0),s.m.i32(0),s.m.i8(col),word];
                s.op(s.entry,"storeOutput.f32",Attr::NoUnwind,s.t.void,5,&args);
            }
            s.m.terminate(s.entry,super::super::bitcode::Term::Ret);
            check(&s)?;
            let root_srvs=s.root_srvs.iter().map(|r|r.0).collect();
            let root_buffer_indices=s.root_buffer_indices.iter().map(|r|r.0).collect();
            let root_cbvs=s.root_cbvs.iter().map(|r|r.0).collect();
            Ok(HostShader {stage:HwStage::Ps,dxil:s.finish(),user_data:vec![],samplers:vec![],static_samplers:vec![],
                root_cbvs,root_srvs,root_uavs:vec![],root_buffer_indices,root_indexed_views:vec![],ray_queries:Default::default()})
        }).unwrap()
    }

    #[test]
    fn per_draw_buffer_indices_use_nonuniform_handles_and_no_index_cbv() {
        let bytes=buffer_pixel();
        let c=Container::parse(&bytes).unwrap();
        // PSV has only the fused row SRV, with no original index CBV range.
        let psv=c.part(FourCC::PSV0).unwrap().data;
        let size=crate::dxbc::u32_at(psv,0).unwrap() as usize;
        assert_eq!(crate::dxbc::u32_at(psv,4+size).unwrap(),1);
    }

    #[test]
    fn extra_primitive_storage_and_live_writes_refuse_instead_of_removing_outputs() {
        scoped(&Layout::default(),||{
            let mut s=Shader::new(false);
            s.mesh=Some(super::super::shader::Mesh {max_vertices:256,max_primitives:256,topology:2});
            s.threads=Some([32,1,1]);
            s.outputs=(0..32).map(|row|SigElement {cols:4,usage:15,..element(row)}).collect();
            let original=s.outputs.clone();
            prepare(&mut s)?;
            assert!(check(&s).is_err());
            assert_eq!(s.outputs,original);
            assert_eq!(s.mesh.unwrap().max_vertices,256);
            let mut s=Shader::new(true);prepare(&mut s)?;
            s.root_uav_handle(254);
            assert!(check(&s).is_err());
            Ok(())
        }).unwrap();
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "CPU-only own process with matching DXIL validator; validates native synthetic mesh and pixel variants"]
    fn native_synthetic_mesh_and_pixel_transport_validate_without_a_device() {
        let pixel=scoped(&Layout {user:Some((16,4)),buffers:vec![]},pixel_words).unwrap();
        let mesh=scoped(&Layout::default(),||super::super::tests::triangle_mesh(0x20_0400)).unwrap();
        let mut validator=super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()).unwrap();
        for shader in [mesh,pixel] {
            validator.validate(&mut shader.dxil.clone()).unwrap();
        }
        validator.validate(&mut buffer_pixel()).unwrap();
        eprintln!("native synthetic mesh/pixel and indexed-buffer variants validated; no GPU device");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "CPU-only explicit shared fusion variants; matching DXIL validator, no GPU device"]
    fn shared_native_mesh_pixel_and_buffer_variants_validate_without_device() {
        let mesh=scoped_shared(||scoped(&Layout::default(),||super::super::tests::triangle_mesh(0x20_0400))).unwrap();
        let pixel=scoped_shared(||scoped(&Layout {user:Some((16,4)),buffers:vec![]},pixel_words)).unwrap();
        let buffer=scoped_shared(||Ok(buffer_pixel_shader())).unwrap();
        let mut validator=super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()).unwrap();
        for shader in [mesh,pixel,buffer] {
            assert!(shader.root_cbvs.contains(&MODE_SLOT));
            validator.validate(&mut shader.dxil.clone()).unwrap();
        }
        eprintln!("shared synthetic native mesh, pixel and buffer-index variants validated; no GPU device");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "tiny RTX4080-only process: MESH_FUSION_HARDWARE_TEST=1/debug, matching Agility; native emitted shaders, six4x4 draws,12 mesh groups total"]
    fn native_emitted_draw_rows_and_descriptor_indices_match_exact_pixels() {
        native_draws(false);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "tiny RTX4080-only process: debug/matching Agility; shared native shaders, eighteen4x4 draws,36 mesh groups, ordinary/fused/ordinary selections"]
    fn shared_native_modes_select_original_constants_and_buffer_indices_exactly() {
        native_draws(true);
    }

    #[cfg(windows)]
    fn native_draws(shared: bool) {
        use super::super::host::{Host,Draw,Root};
        use windows::core::Interface;
        use windows::Win32::Graphics::{Direct3D12::*,Dxgi::*};
        assert_eq!(std::env::var("DARNER_MESH_FUSION_HARDWARE_TEST").as_deref(),Ok("1"));
        assert_ne!(std::env::var("DARNER_WARP").as_deref(),Ok("1"));
        let host=Host::new(false).expect("explicit hardware fixture requires adapter");
        // SAFETY: read-only adapter identity query, then a copied debug retrieval
        // filter; all errors/corruption remain visible through test completion.
        let info=unsafe {
            let factory:IDXGIFactory4=CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let adapter:IDXGIAdapter1=factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
            let desc=adapter.GetDesc1().unwrap();
            let end=desc.Description.iter().position(|&c|c==0).unwrap_or(desc.Description.len());
            assert!(String::from_utf16_lossy(&desc.Description[..end]).contains("RTX 4080"));
            assert_eq!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,0);
            let info:ID3D12InfoQueue=host.device.cast().expect("strict debug required");
            let mut ignored=[D3D12_MESSAGE_SEVERITY_WARNING,D3D12_MESSAGE_SEVERITY_INFO,D3D12_MESSAGE_SEVERITY_MESSAGE];
            info.AddRetrievalFilterEntries(&D3D12_INFO_QUEUE_FILTER {DenyList:D3D12_INFO_QUEUE_FILTER_DESC {
                NumSeverities:ignored.len() as u32,pSeverityList:ignored.as_mut_ptr(),..Default::default()},..Default::default()}).unwrap();
            info
        };
        let shaders=|| {
            let mesh=scoped(&Layout::default(),||super::super::tests::triangle_mesh(0x20_0400))?;
            let pixel=scoped(&Layout {user:Some((16,4)),buffers:vec![]},pixel_words)?;
            Ok((mesh,[pixel,buffer_pixel_shader()]))
        };
        let (mut mesh,mut pixels)=if shared {scoped_shared(shaders)} else {shaders()}.unwrap();
        let mut validator=super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()).unwrap();
        validator.validate(&mut mesh.dxil).unwrap();
        let colours=[[0.25f32,0.5,0.75,1.],[1.,0.,1.,1.],[0.75,0.25,0.5,1.],[0.5,0.75,0.25,1.]];
        let mut rows=vec![0u32;4*ROW_STRIDE as usize/4];
        for (i,colour) in colours.iter().enumerate() {
            let at=i*ROW_STRIDE as usize/4;
            rows[at+16..at+20].copy_from_slice(&colour.map(f32::to_bits));
            rows[at+63]=u32::from(i==1 || i==2);
        }
        let mut prefix=vec![0u32;144];prefix[5]=4;prefix[16..20].copy_from_slice(&[1,1,2,3]);
        for (indexed,pixel) in pixels.iter_mut().enumerate() {
            validator.validate(&mut pixel.dxil).unwrap();
            let (root,pipeline)=host.mesh_pipeline(&mesh,pixel).unwrap();
            let modes:&[bool]=if shared {&[false,true,false]} else {&[true]};
            for &enabled in modes {for (groups,row) in [(1,0usize),(2,2),(3,3)] {
                // Host's synthetic root layout: two stage-local user blocks,
                // sorted shared SRVs248/249, then the optional index word.
                let mut original=vec![0;pixel.user_data_dwords().max(1) as usize];
                if indexed==0 {original[..4].copy_from_slice(&colours[1].map(f32::to_bits));}
                let mut roots=vec![(0,Root::Constants(vec![0])),(1,Root::Constants(original)),
                    (2,Root::View {srv:true,data:rows.clone()}),(3,Root::View {srv:true,data:prefix.clone()})];
                if shared {roots.push((4,Root::View {srv:false,data:vec![u32::from(enabled)]}));}
                if indexed!=0 {
                    // Both views stay alive. The last root index is deliberately
                    // wrong for row0/3; the fused pixel must use its own row63.
                    let param=if shared {5}else{4};
                    roots.push((param,Root::IndexedBuffer(colours[0].map(f32::to_bits).to_vec())));
                    roots.push((param,Root::IndexedBuffer(colours[2].map(f32::to_bits).to_vec())));
                    if shared {roots.push((param,Root::Constants(vec![0])));}
                }
                let actual=host.draw(&root,&pipeline,&Draw {roots,textures:&[],samplers:&[],vertices:&[],stride:0,size:(4,4),mesh_groups:groups}).unwrap();
                let expected=if indexed==0 {colours[if enabled {row}else{1}]}else{colours[if enabled && row==2 {2}else{0}]};
                assert_eq!(actual,vec![expected;16],"groups={groups}, indexed={indexed}, enabled={enabled}");
                // SAFETY: read-only debug queue after synchronous completion.
                assert_eq!(unsafe {info.GetNumStoredMessagesAllowedByRetrievalFilter()},0,"D3D12 validation error");
            }}
        }
        eprintln!("required native fusion hardware fixture passed: shared={shared}, {} mesh groups, exact root colours and descriptor indices",if shared {36}else{12});
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "CPU-only supplied shader pair: DARNER_FUSION_TEST_MESH/PIXEL, ROOT_BUFFER_INDICES=1, matching validator; no GPU"]
    fn supplied_pair_can_be_translated_and_validated_without_device_creation() {
        supplied_pair(false);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "CPU-only supplied shared pair: external source containers and matching validator; no GPU"]
    fn shared_supplied_pair_validates_and_retains_ordinary_translation() {
        supplied_pair(true);
    }

    #[cfg(windows)]
    fn supplied_pair(shared: bool) {
        let (Some(ms),Some(ps))=(std::env::var_os("DARNER_FUSION_TEST_MESH"),std::env::var_os("DARNER_FUSION_TEST_PIXEL")) else {return};
        let mesh_source=std::fs::read(ms).unwrap();let pixel_source=std::fs::read(ps).unwrap();
        let ordinary_mesh=super::super::translate(&mesh_source).unwrap();
        let ordinary_pixel=super::super::translate(&pixel_source).unwrap();
        let mut next=0;
        let mut layout=|shader:&HostShader| {
            let n=shader.user_data_dwords();
            let user=(n!=0).then_some((next,n));next+=n;
            let buffers=shader.root_buffer_indices.iter().map(|&index| {let at=next;next+=1;(index,at)}).collect();
            Layout {user,buffers}
        };
        let mesh_layout=layout(&ordinary_mesh);let pixel_layout=layout(&ordinary_pixel);
        eprintln!("supplied pair original root words: {next}; mesh {:?}; pixel {:?}",mesh_layout,pixel_layout);
        let pixel=if shared {pixel_shared(&pixel_source,&pixel_layout)} else {pixel(&pixel_source,&pixel_layout)}.unwrap();
        let mesh=if shared {mesh_shared(&mesh_source,&mesh_layout,Some(&pixel.dxil))} else {mesh(&mesh_source,&mesh_layout,Some(&pixel.dxil))}.unwrap();
        for (actual,original) in [(&mesh,&ordinary_mesh),(&pixel,&ordinary_pixel)] {
            assert_eq!(actual.user_data,original.user_data);
            assert_eq!(actual.root_buffer_indices,original.root_buffer_indices);
            let cbvs:Vec<_>=actual.root_cbvs.iter().copied().filter(|slot|!shared || *slot!=MODE_SLOT).collect();
            assert_eq!(cbvs,original.root_cbvs);
        }
        let mut validator=super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()).unwrap();
        for shader in [&mesh,&pixel] {
            validator.validate(&mut shader.dxil.clone()).unwrap();
            eprintln!("fused {:?}: {} bytes, root SRVs {:?}, buffer indices {:?}",shader.stage,shader.dxil.len(),shader.root_srvs,shader.root_buffer_indices);
        }
        assert_eq!(super::super::translate(&mesh_source).unwrap(),ordinary_mesh);
        assert_eq!(super::super::translate(&pixel_source).unwrap(),ordinary_pixel);
        eprintln!("required supplied fusion pair translated and validated; ordinary modules unchanged; no GPU device");
    }
}
