//! Exact rendered comparisons of the real SSA pass, including overwritten
//! outputs, primitive holes, empty work and lanes leaving on different paths.
use super::*;
use crate::emit::{bitcode::{Attr,Bin,Cast,Term,V,pred},container::SigElement,shader::Mesh,UserData};

fn element(name:&str,kind:u8,row:u32) -> SigElement {
    SigElement {name:name.into(),index:0,kind,comp:9,interp:if kind==3{4}else if kind==16{0}else{2},
        row:Some(row),col:0,cols:4,usage:15,half:false}
}
fn packaged(s:Shader,stage:HwStage) -> HostShader {
    let user_data=(0..s.user_data).map(|i|UserData {index:i,slot:0,root:crate::RootType::Constants,dword:i}).collect();
    HostShader {stage,dxil:s.finish(),user_data,samplers:vec![],static_samplers:vec![],root_cbvs:vec![],root_srvs:vec![],root_uavs:vec![],
        root_buffer_indices:vec![],root_indexed_views:vec![],ray_queries:Default::default()}
}

fn vertex(s:&mut Shader,b:usize,flat:V,id:u32,values:[V;4]) {
    for (col,value) in values.into_iter().enumerate() {
        let args=[s.m.i32(id),s.m.i32(0),s.m.i8(col as u8),value,flat];
        s.op(b,"storeVertexOutput.f32",Attr::NoUnwind,s.t.void,171,&args);
    }
}

fn shader(threads:u32,deferred:bool) -> HostShader {
    let mut s=Shader::new(false);s.threads=Some([threads,1,1]);s.user_data=4;
    s.mesh=Some(Mesh {max_vertices:128,max_primitives:128,topology:2});
    s.outputs=vec![element("SV_Position",3,0),element("COLOR",0,1)];
    let mut attribute=element("TEXCOORD",0,0);attribute.cols=1;attribute.usage=1;attribute.interp=1;
    s.prims=vec![attribute];
    let e=s.entry;let z=s.m.i32(0);let one=s.m.i32(1);let maximum=s.m.i32(128);
    let flat=s.op(e,"flattenedThreadIdInGroup.i32",Attr::ReadNone,s.t.i32,96,&[]);
    if !deferred {
        s.op(e,"setMeshOutputCounts",Attr::NoUnwind,s.t.void,168,&[maximum,maximum]);
        for offset in (0..128).step_by(threads as usize) {
            let k=s.m.i32(offset);let at=s.m.bin(e,Bin::Add,flat,k);
            s.op(e,"emitIndices",Attr::NoUnwind,s.t.void,169,&[at,z,z,z]);
        }
    }
    let h=s.user_data_handle();let params=s.op(e,"cbufferLoadLegacy.i32",Attr::ReadOnly,s.t.cbuf_ret,59,&[h,z]);
    let [count,hole,rewrite,early]=[0,1,2,3].map(|i|s.m.extract(e,params,i));
    let [fz,fo,minus,three]=[0.,1.,-1.,3.].map(|v:f32|s.m.f32(v.to_bits()));
    // An outside position for vertex0 also gives the empty reference defined
    // values; the normal vertex path overwrites it later.
    let init=s.m.new_block();let body=s.m.new_block();let first=s.m.cmp(e,pred::EQ,flat,z);
    s.m.terminate(e,Term::CondBr(first,init,body));
    let outside=s.m.f32((-2f32).to_bits());vertex(&mut s,init,flat,0,[outside,outside,fz,fo]);s.m.terminate(init,Term::Br(body));
    let enabled=s.m.cmp(body,pred::NE,early,z);let cutoff=s.m.i32(32);let past=s.m.cmp(body,pred::IUGE,flat,cutoff);
    let leave=s.m.bin(body,Bin::And,enabled,past);let quit=s.m.new_block();let draw=s.m.new_block();
    s.m.terminate(body,Term::CondBr(leave,quit,draw));s.m.terminate(quit,Term::Ret);
    let within=s.m.cmp(draw,pred::IULT,flat,count);let put=s.m.new_block();let after=s.m.new_block();
    s.m.terminate(draw,Term::CondBr(within,put,after));
    let xone=s.m.cmp(put,pred::EQ,flat,one);let two=s.m.i32(2);let ytwo=s.m.cmp(put,pred::EQ,flat,two);
    let x=s.m.select(put,xone,three,minus);let y=s.m.select(put,ytwo,three,minus);
    vertex(&mut s,put,flat,0,[x,y,fz,fo]);
    let f=s.m.cast(put,Cast::UiToFp,flat,s.t.f32);let quarter=s.m.f32(0.25f32.to_bits());let colour=s.m.bin(put,Bin::Mul,f,quarter);
    vertex(&mut s,put,flat,1,[quarter,colour,quarter,fo]);
    let change=s.m.cmp(put,pred::NE,rewrite,z);let again=s.m.new_block();let written=s.m.new_block();
    s.m.terminate(put,Term::CondBr(change,again,written));
    vertex(&mut s,again,flat,1,[colour,quarter,fo,fo]);s.m.terminate(again,Term::Br(written));s.m.terminate(written,Term::Br(after));
    let enough=s.m.i32(3);let enough=s.m.cmp(after,pred::IUGE,count,enough);let is=s.m.cmp(after,pred::EQ,flat,hole);
    let emits=s.m.bin(after,Bin::And,enough,is);let primitive=s.m.new_block();let end=s.m.new_block();
    s.m.terminate(after,Term::CondBr(emits,primitive,end));s.op(primitive,"emitIndices",Attr::NoUnwind,s.t.void,169,&[flat,z,one,two]);
    let value=s.m.cast(primitive,Cast::UiToFp,flat,s.t.f32);let scale=s.m.f32((1f32/128.).to_bits());
    let value=s.m.bin(primitive,Bin::Mul,value,scale);let column=s.m.i8(0);
    s.op(primitive,"storePrimitiveOutput.f32",Attr::NoUnwind,s.t.void,172,&[z,z,column,value,flat]);
    let erase=s.m.cmp(primitive,pred::EQ,rewrite,two);let clear=s.m.new_block();
    s.m.terminate(primitive,Term::CondBr(erase,clear,end));
    s.op(clear,"emitIndices",Attr::NoUnwind,s.t.void,169,&[flat,z,z,z]);s.m.terminate(clear,Term::Br(end));
    s.m.terminate(end,Term::Ret);
    if deferred {scoped(||finish(&mut s,flat)).unwrap();}
    packaged(s,HwStage::Ms)
}

fn pixel() -> HostShader {
    let mut s=Shader::new(true);s.inputs=vec![element("COLOR",0,0)];s.outputs=vec![element("SV_Target",16,0)];
    let mut attribute=element("TEXCOORD",0,1);attribute.cols=1;attribute.usage=1;attribute.interp=1;s.inputs.push(attribute);
    for col in 0..4 {
        let args=[s.m.i32(0),s.m.i32(0),s.m.i8(col),s.m.undef(s.t.i32)];
        let mut v=s.op(s.entry,"loadInput.f32",Attr::ReadOnly,s.t.f32,4,&args);
        if col==0 {
            let args=[s.m.i32(1),s.m.i32(0),s.m.i8(0),s.m.undef(s.t.i32)];
            let primitive=s.op(s.entry,"loadInput.f32",Attr::ReadOnly,s.t.f32,4,&args);
            v=s.m.bin(s.entry,Bin::Add,v,primitive);
        }
        let args=[s.m.i32(0),s.m.i32(0),s.m.i8(col),v];s.op(s.entry,"storeOutput.f32",Attr::NoUnwind,s.t.void,5,&args);
    }
    s.m.terminate(s.entry,Term::Ret);packaged(s,HwStage::Ps)
}

#[test]
fn rejects_cycles_and_existing_group_barriers_before_execution() {
    let make=||{
        let mut s=Shader::new(false);s.threads=Some([32,1,1]);s.mesh=Some(Mesh {max_vertices:32,max_primitives:32,topology:2});
        let flat=s.op(s.entry,"flattenedThreadIdInGroup.i32",Attr::ReadNone,s.t.i32,96,&[]);(s,flat)
    };
    let (mut s,flat)=make();s.m.terminate(s.entry,Term::Br(s.entry));assert!(scoped(||finish(&mut s,flat)).is_err());
    let (mut s,flat)=make();let mode=s.m.i32(9);s.op(s.entry,"barrier",Attr::NoDuplicate,s.t.void,80,&[mode]);
    s.m.terminate(s.entry,Term::Ret);assert!(scoped(||finish(&mut s,flat)).is_err());
    let (mut s,flat)=make();s.lds_dwords=1;s.m.terminate(s.entry,Term::Ret);assert!(scoped(||finish(&mut s,flat)).is_err());
    assert!(!enabled());
}

#[test]
fn emitted_variants_validate_without_creating_a_device() {
    let Some(path)=crate::emit::validator::Validator::default_path() else{return};
    let mut validator=crate::emit::validator::Validator::load(Some(&path)).unwrap();
    for threads in [32,64,128] {for deferred in [false,true] {
        let mut s=shader(threads,deferred);validator.validate(&mut s.dxil).unwrap();
    }}
    validator.validate(&mut pixel().dxil).unwrap();
}

#[test]
#[ignore = "owned strict WARP process; original/deferred exact pixels with holes, overwrites, early lane exits and multiple groups"]
fn deferred_outputs_preserve_exact_pixels_with_holes_and_early_exits() {
    check_pixels(true);
}

#[test]
#[ignore = "tiny explicitly requested RTX4080 process with MESH_OUTPUT_HARDWARE_TEST=1; exact same synthetic pixel cases"]
fn deferred_outputs_match_exact_pixels_on_requested_rtx4080() {
    assert!(std::env::var("DARNER_MESH_OUTPUT_HARDWARE_TEST").is_ok_and(|v|v=="1"));
    assert!(!std::env::var("DARNER_WARP").is_ok_and(|v|v=="1"));
    let (_,name,_)=crate::emit::host::hardware_adapter().expect("hardware required");
    assert!(name.contains("RTX 4080"),"unexpected adapter {name}");
    check_pixels(false);
}

fn check_pixels(warp:bool) {
    use crate::emit::host::{Host,Draw,Root};
    use windows::{core::Interface,Win32::Graphics::Direct3D12::*};
    let host=Host::new(warp).expect("requested device required");
    let info:ID3D12InfoQueue=host.device.cast().expect("strict layer required");
    let mut severities=[D3D12_MESSAGE_SEVERITY_WARNING,D3D12_MESSAGE_SEVERITY_INFO,D3D12_MESSAGE_SEVERITY_MESSAGE];
    // SAFETY: the device copies this filter; errors/corruption stay visible.
    unsafe {info.AddRetrievalFilterEntries(&D3D12_INFO_QUEUE_FILTER {DenyList:D3D12_INFO_QUEUE_FILTER_DESC {
        NumSeverities:3,pSeverityList:severities.as_mut_ptr(),..Default::default()},..Default::default()}).unwrap();}
    let mut validator=crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap();
    let mut ps=pixel();validator.validate(&mut ps.dxil).unwrap();
    for threads in [32,64,128] {
        let pipelines:Vec<_>=[false,true].into_iter().map(|deferred|{
            let mut ms=shader(threads,deferred);validator.validate(&mut ms.dxil).unwrap();host.mesh_pipeline(&ms,&ps).unwrap()
        }).collect();
        for params in [[0,0,0,0],[3,0,0,0],[3,17,1,0],[3,17,0,1],[3,17,2,0],[threads,threads-1,1,0]] {
            let mut expected=None;
            for (root,pso) in &pipelines {
                let got=host.draw(root,pso,&Draw {roots:vec![(0,Root::Constants(params.to_vec())),(1,Root::Constants(vec![0]))],
                    textures:&[],samplers:&[],vertices:&[],stride:0,size:(16,16),mesh_groups:4}).unwrap();
                if params[0]==0 || params[2]==2{assert_eq!(got,vec![[0.;4];256]);}
                else{assert!(got.iter().any(|p|p[3]==1.),"reference must draw");}
                if let Some(expected)=&expected{assert_eq!(&got,expected,"threads{threads}, params{params:?}");}else{expected=Some(got);}
            }
        }
    }
    // SAFETY: read-only diagnostic query after synchronous software completion.
    assert_eq!(unsafe{info.GetNumStoredMessagesAllowedByRetrievalFilter()},0);
}

#[test]
#[ignore = "CPU-only supplied mesh/pixel containers outside repo, MESH_OUTPUT_TEST_MESH/PIXEL; validator only"]
fn supplied_mesh_validates_and_keeps_the_original_binding_contract() {
    let (Some(ms),Some(ps))=(std::env::var_os("DARNER_MESH_OUTPUT_TEST_MESH"),std::env::var_os("DARNER_MESH_OUTPUT_TEST_PIXEL")) else{return};
    let ms=std::fs::read(ms).unwrap();let ps=std::fs::read(ps).unwrap();
    let ps=crate::emit::link_pixel(&ps).unwrap();let original=crate::emit::link_mesh(&ms,Some(&ps.dxil)).unwrap();
    let mut deferred=mesh(&ms,Some(&ps.dxil)).unwrap();
    assert_eq!(deferred.user_data,original.user_data);assert_eq!(deferred.root_cbvs,original.root_cbvs);
    assert_eq!(deferred.root_srvs,original.root_srvs);assert_eq!(deferred.root_uavs,original.root_uavs);
    assert_eq!(deferred.samplers,original.samplers);assert_eq!(deferred.static_samplers,original.static_samplers);
    assert_eq!(deferred.root_buffer_indices,original.root_buffer_indices);assert_eq!(deferred.root_indexed_views,original.root_indexed_views);
    assert_eq!(deferred.ray_queries,original.ray_queries);
    crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap().validate(&mut deferred.dxil).unwrap();
    assert_eq!(crate::emit::link_mesh(&ms,Some(&ps.dxil)).unwrap(),original);
    eprintln!("supplied deferred mesh validated without GPU: {} -> {} bytes; bindings retained",original.dxil.len(),deferred.dxil.len());
}
