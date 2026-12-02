//! Bounded root-buffer indices use the same SRV/UAV descriptors as root tables.
//! Test physical neighbours as well as view contents: an unchecked GPU address
//! could read/write the poison beyond the one-element descriptor.
//! Ported from local95103f5c and its later graphics fixture to the reworked
//! renderer (2026-12-02); the runtime binding test also exposed the separate
//! null USER_VIEW_BIAS lookup, now covered by the GPU crate's null test.
use super::{HostShader, RootBufferIndex, host::{Host, Dispatch, Root, View, Stride}};
use super::bitcode::{Attr, Term};
use super::shader::{Shader, ROOT_BUFFER_INDICES_HERE};

struct Reset(Option<bool>);
impl Drop for Reset { fn drop(&mut self) { ROOT_BUFFER_INDICES_HERE.set(self.0); } }

fn strict_queue(host: &Host) -> windows::Win32::Graphics::Direct3D12::ID3D12InfoQueue {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D12::*;
    let info: ID3D12InfoQueue = host.device.cast().expect("strict debug layer required");
    let mut ignored = [D3D12_MESSAGE_SEVERITY_WARNING,D3D12_MESSAGE_SEVERITY_INFO,D3D12_MESSAGE_SEVERITY_MESSAGE];
    // SAFETY: this software device copies the live retrieval-filter array;
    // errors and corruption remain visible and are checked after completion.
    unsafe { info.AddRetrievalFilterEntries(&D3D12_INFO_QUEUE_FILTER {
        DenyList:D3D12_INFO_QUEUE_FILTER_DESC { NumSeverities:ignored.len() as u32,
            pSeverityList:ignored.as_mut_ptr(),..Default::default() },..Default::default()
    }).unwrap(); }
    info
}

fn host_shader(s: Shader, stage: crate::HwStage) -> HostShader {
    let root_srvs=s.root_srvs.iter().map(|r| r.0).collect();
    let root_uavs=s.root_uavs.iter().map(|r| r.0).collect();
    let root_buffer_indices=s.root_buffer_indices.iter().map(|r| r.0).collect();
    HostShader { stage,dxil:s.finish(),user_data:Vec::new(),samplers:Vec::new(),
        static_samplers:Vec::new(),root_cbvs:Vec::new(),root_srvs,root_uavs,root_buffer_indices,
        root_indexed_views:Vec::new(),ray_queries:Default::default() }
}

#[test]
#[ignore = "software-only own process: DARNER_WARP=1, DARNER_D3D12_DEBUG=1, matching Agility/WARP"]
fn indexed_pixel_buffer_renders_every_expected_pixel() {
    use super::container::SigElement;
    let element=|name:&str,kind,interp| SigElement { name:name.into(),index:0,kind,comp:9,
        interp,row:Some(0),col:0,cols:4,usage:15,half:false };
    let mut vs=Shader::new(false);
    vs.inputs.push(element("POSITION",0,0));
    vs.outputs.push(element("SV_Position",3,4));
    for col in 0..4 {
        let args=[vs.m.i32(0),vs.m.i32(0),vs.m.i8(col),vs.m.undef(vs.t.i32)];
        let value=vs.op(vs.entry,"loadInput.f32",Attr::ReadOnly,vs.t.f32,4,&args);
        let args=[vs.m.i32(0),vs.m.i32(0),vs.m.i8(col),value];
        vs.op(vs.entry,"storeOutput.f32",Attr::NoUnwind,vs.t.void,5,&args);
    }
    vs.m.terminate(vs.entry,Term::Ret);
    let mut vs=host_shader(vs,crate::HwStage::Vs);
    let reset=Reset(ROOT_BUFFER_INDICES_HERE.replace(Some(true)));
    let mut ps=Shader::new(true);
    let buffer=ps.root_srv_handle(0);
    drop(reset);
    ps.outputs.push(element("SV_Target",16,0));
    let args=[buffer,ps.m.i32(0),ps.m.undef(ps.t.i32),ps.m.i8(15),ps.m.i32(4)];
    let values=ps.op(ps.entry,"rawBufferLoad.f32",Attr::ReadOnly,ps.t.res_ret,139,&args);
    for col in 0..4 {
        let value=ps.m.extract(ps.entry,values,u32::from(col));
        let args=[ps.m.i32(0),ps.m.i32(0),ps.m.i8(col),value];
        ps.op(ps.entry,"storeOutput.f32",Attr::NoUnwind,ps.t.void,5,&args);
    }
    ps.m.terminate(ps.entry,Term::Ret);
    let mut ps=host_shader(ps,crate::HwStage::Ps);
    let mut validator=super::validator::Validator::load(super::validator::Validator::default_path().as_deref()).unwrap();
    validator.validate(&mut vs.dxil).unwrap();
    validator.validate(&mut ps.dxil).unwrap();
    let host=Host::new(true).expect("software host required");
    let info=strict_queue(&host);
    let (root,pipeline)=host.pipeline(&vs,&ps).unwrap();
    let expected=[0.25f32,0.5,0.75,1.0];
    let pixels=host.draw(&root,&pipeline,&super::host::Draw {
        roots:vec![(0,Root::Constants(vec![0])),(1,Root::Constants(vec![0])),
            (2,Root::IndexedBuffer(expected.map(f32::to_bits).to_vec()))],
        textures:&[],samplers:&[],vertices:&[-1.,-1.,0.,1., 3.,-1.,0.,1., -1.,3.,0.,1.],
        stride:16,size:(4,4),mesh_groups:0,
    }).unwrap();
    assert_eq!(pixels,vec![expected;16]);
    // SAFETY: read-only query after software completion.
    assert_eq!(unsafe { info.GetNumStoredMessagesAllowedByRetrievalFilter() },0,"D3D12 validation error");
}

fn shader(indexed: bool, read: u32, write: u32) -> HostShader {
    let _reset = Reset(ROOT_BUFFER_INDICES_HERE.replace(Some(indexed)));
    let mut s = Shader::new(false);
    s.threads = Some([1,1,1]);
    let b = s.entry;
    let srv = s.root_srv_handle(0);
    let uav = s.root_uav_handle(1);
    let (offset, undef, mask, align) = (s.m.i32(read),s.m.undef(s.t.i32),s.m.i8(1),s.m.i32(4));
    let result_type = s.m.named_struct("dx.types.ResRet.i32",vec![s.t.i32;5]);
    let loaded = s.op(b,"rawBufferLoad.i32",Attr::ReadOnly,result_type,139,&[srv,offset,undef,mask,align]);
    let value = s.m.extract(b,loaded,0);
    let offset = s.m.i32(write);
    s.op(b,"rawBufferStore.i32",Attr::NoUnwind,s.t.void,140,&[uav,offset,undef,value,undef,undef,undef,mask,align]);
    s.m.terminate(b,Term::Ret);
    let root_srvs = s.root_srvs.iter().map(|r| r.0).collect();
    let root_uavs = s.root_uavs.iter().map(|r| r.0).collect();
    let root_buffer_indices = s.root_buffer_indices.iter().map(|r| r.0).collect();
    HostShader { stage: crate::HwStage::Cs, dxil:s.finish(),user_data:Vec::new(),samplers:Vec::new(),
        static_samplers:Vec::new(),root_cbvs:Vec::new(),root_srvs,root_uavs,root_buffer_indices,
        root_indexed_views:Vec::new(),ray_queries:Default::default() }
}

#[test]
fn metadata_keeps_user_words_unchanged_and_names_each_buffer_kind() {
    let old = shader(false,0,0);
    let new = shader(true,0,0);
    assert_eq!(old.user_data_dwords(),new.user_data_dwords());
    assert_eq!(old.root_srvs,[0]);
    assert_eq!(old.root_uavs,[1]);
    assert!(new.root_srvs.is_empty() && new.root_uavs.is_empty());
    assert_eq!(new.root_buffer_indices,[RootBufferIndex {slot:0,writable:false},RootBufferIndex {slot:1,writable:true}]);
    let _reset=Reset(ROOT_BUFFER_INDICES_HERE.replace(Some(true)));
    let mut boundaries=Shader::new(false);
    for slot in [63,64,255] {
        boundaries.root_srv_handle(slot);
        boundaries.root_uav_handle(slot);
    }
    assert_eq!(boundaries.root_buffer_indices.iter().map(|r|r.0).collect::<Vec<_>>(),
        [RootBufferIndex {slot:63,writable:false},RootBufferIndex {slot:63,writable:true}]);
    assert_eq!(boundaries.root_srvs.iter().map(|r|r.0).collect::<Vec<_>>(),[64,255]);
    assert_eq!(boundaries.root_uavs.iter().map(|r|r.0).collect::<Vec<_>>(),[64,255]);
}

#[test]
#[ignore = "software-only own process: DARNER_WARP=1, DARNER_D3D12_DEBUG=1, matching Agility/WARP"]
fn indexed_buffers_keep_bounds_null_views_and_descriptor_selection() {
    let host = Host::new(true).expect("software host required");
    let info = strict_queue(&host);
    let poison = [0xdeadbeefu32;4];
    let a = [0x12345678,0x99999999,0x88888888,0x77777777];
    let other = [0xcafebabe,0x66666666,0x55555555,0x44444444];
    for (read,write,source,destination,expected) in [
        (0,0,0,2,vec![a[0],poison[1],poison[2],poison[3]]),
        (0,0,1,2,vec![other[0],poison[1],poison[2],poison[3]]),
        (4,0,0,2,vec![0,poison[1],poison[2],poison[3]]),
        (0,4,0,2,poison.to_vec()),
        (0,0,3,2,vec![0,poison[1],poison[2],poison[3]]),
        (0,0,0,4,poison.to_vec()),
    ] {
        let mut program = shader(true,read,write);
        super::validator::Validator::load(super::validator::Validator::default_path().as_deref()).unwrap()
            .validate(&mut program.dxil).unwrap();
        let (root,pipeline) = host.compute_pipeline(&program).unwrap();
        let views = [View::Buffer {data:&a,stride:Stride::RawRange(1)},
            View::Buffer {data:&other,stride:Stride::RawRange(1)},
            View::RawUavRange {data:&poison,elements:1},View::NullRawSrv,View::NullRawUav];
        let got = host.dispatch(&root,&pipeline,&Dispatch {
            roots:vec![(0,Root::Constants(vec![0])),(1,Root::Constants(vec![source])),(2,Root::Constants(vec![destination]))],
            views:&views,samplers:&[],groups:[1,1,1],
        }).unwrap();
        assert_eq!(got,[expected],"read={read} write={write} source={source} destination={destination}");
        // SAFETY: read-only validation query on the completed software device.
        assert_eq!(unsafe { info.GetNumStoredMessagesAllowedByRetrievalFilter() },0,"D3D12 validation error");
    }
}
