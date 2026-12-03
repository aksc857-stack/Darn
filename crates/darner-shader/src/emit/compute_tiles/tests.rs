//! Bijection and exact GPU coverage, including the partial final strip.
use super::*;
use crate::{HwStage, RootType};
use crate::emit::{HostShader, UserData, bitcode::{Attr, Term}};

fn reference([x,y,z]: [u32;3], [gx,gy]: [u32;2]) -> [u32;3] {
    if gx<=16 || gy<=1 || gx>65535 || gy>65535 {return [x,y,z];}
    let mut linear=u64::from(y)*u64::from(gx)+u64::from(x);
    for first in (0..gx).step_by(16) {
        let width=(gx-first).min(16);
        let count=u64::from(width)*u64::from(gy);
        if linear<count {return [first+(linear%u64::from(width)) as u32,(linear/u64::from(width)) as u32,z];}
        linear-=count;
    }
    panic!("outside the dispatch grid");
}

#[test]
fn strips_cover_every_group_once_including_small_and_partial_grids() {
    for gx in 1..=65 {for gy in 1..=19 {
        let mut seen=vec![false;(gx*gy) as usize];
        for y in 0..gy {for x in 0..gx {
            let [a,b,z]=reference([x,y,7],[gx,gy]);
            assert!(a<gx && b<gy);assert_eq!(z,7);
            assert!(!std::mem::replace(&mut seen[(b*gx+a) as usize],true));
        }}
        assert!(seen.iter().all(|v|*v));
    }}
    for grid in [[0,0],[17,0],[65536,3],[17,65536]] {
        assert_eq!(reference([3,2,9],grid),[3,2,9]);
    }
    assert_eq!(reference([65534,65534,65534],[65535,65535]),[65534,65534,65534]);
    assert_eq!(reference([16,0,2],[17,3]),[0,1,2]);
    assert_eq!(reference([14,2,2],[17,3]),[16,0,2]);
}

#[test]
fn filters_require_full_hashes_and_bound_the_number_of_programs() {
    assert_eq!(picks("all,1111, 0123456789ABCDEF ,not-a-real-hash!!"),["0123456789abcdef"]);
    assert_eq!(picks(&vec!["0123456789abcdef";40].join(",")).len(),32);
}

fn native(on: bool) -> HostShader {
    struct Reset(Option<bool>);
    impl Drop for Reset {fn drop(&mut self){TEST_ON.set(self.0);}}
    let _reset=Reset(TEST_ON.replace(Some(on)));
    // Capture GroupId.xy before s1 becomes the descriptor-table pointer's
    // high half, then load a real table descriptor for two observable stores.
    let words=[0x7E02_0201u32,0x7E04_0202,0xBE81_0380,0xF408_0200,0xFA00_0000,
        0xE070_0000,0x8002_0100,0xE070_0004,0x8002_0200,0xBF81_0000];
    let n=crate::NativeProgram {stage:HwStage::Cs,wave64:false,vgprs:3,
        layout:vec![crate::RootParam {root:RootType::Table,table_offset_dwords:0,sgprs:1,base_register:0,user_data:0,slot:0}],
        used:vec![crate::UsedResource {kind:crate::ResourceType::Uav,root:RootType::Table,table_offset_dwords:0,
            lower_bound:0,stride:4,dwords:4,user_data:0,slot:0}],
        io:crate::native::StageIo::Cs(crate::native::ComputeIo {rsrc2:(1<<1)|(3<<7),threads:[1,1,1]}),
        code:words.iter().flat_map(|w|w.to_le_bytes()).collect()};
    let bytes=crate::dxbc::build(&[]);let c=crate::Container::parse(&bytes).unwrap();
    let p=crate::ir::build(&n.patched_code(),false,n.vgprs).unwrap();
    let st=crate::structure::structure(&p).unwrap();
    let r=crate::resource::track(&p,&n.layout,n.stage,Some(&st)).unwrap();
    let io=crate::io::raise(&p,&n).unwrap();
    crate::emit::emit(&c,&n,&p,&st,&io,&r).unwrap()
}

#[test]
fn native_group_inputs_add_grid_words_only_for_the_selected_variant() {
    let before=native(false);let tiled=native(true);let after=native(false);
    assert_eq!(before,after);
    assert!(before.user_data.iter().all(|u|!matches!(u.root,RootType::Other(USER_COMPUTE_GRID_X|USER_COMPUTE_GRID_Y))));
    for kind in [USER_COMPUTE_GRID_X,USER_COMPUTE_GRID_Y] {
        assert_eq!(tiled.user_data.iter().filter(|u|u.root==RootType::Other(kind)).count(),1);
    }
    assert_eq!(tiled.root_uavs,before.root_uavs);
}

#[cfg(windows)]
#[test]
#[ignore = "CPU-only supplied compute containers outside the repo, DARNER_COMPUTE_TILE_TEST_SOURCES; matching validator, no device"]
fn supplied_compute_variants_validate_and_retain_resources() {
    let Some(paths)=std::env::var_os("DARNER_COMPUTE_TILE_TEST_SOURCES") else {return};
    struct Reset(Option<bool>);
    impl Drop for Reset {fn drop(&mut self){TEST_ON.set(self.0);}}
    let _reset=Reset(TEST_ON.replace(Some(false)));
    let mut validator=crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap();
    for path in std::env::split_paths(&paths) {
        let source=std::fs::read(&path).unwrap();
        TEST_ON.set(Some(false));let ordinary=crate::emit::translate(&source).unwrap();
        TEST_ON.set(Some(true));let mut tiled=crate::emit::translate(&source).unwrap();
        assert_eq!(tiled.stage,HwStage::Cs);
        for kind in [USER_COMPUTE_GRID_X,USER_COMPUTE_GRID_Y] {
            assert_eq!(tiled.user_data.iter().filter(|u|u.root==RootType::Other(kind)).count(),1);
        }
        assert_eq!(tiled.root_cbvs,ordinary.root_cbvs);assert_eq!(tiled.root_srvs,ordinary.root_srvs);
        assert_eq!(tiled.root_uavs,ordinary.root_uavs);assert_eq!(tiled.samplers,ordinary.samplers);
        assert_eq!(tiled.static_samplers,ordinary.static_samplers);
        assert_eq!(tiled.root_buffer_indices,ordinary.root_buffer_indices);
        assert_eq!(tiled.root_indexed_views,ordinary.root_indexed_views);assert_eq!(tiled.ray_queries,ordinary.ray_queries);
        let bindings=|s:&HostShader|{
            let mut entries=s.user_data.iter().filter(|u|!matches!(u.root,RootType::Other(USER_COMPUTE_GRID_X|USER_COMPUTE_GRID_Y)))
                .map(|u|format!("{:?}:{}:{}",u.root,u.slot,u.dword)).collect::<Vec<_>>();
            entries.sort();entries
        };
        assert_eq!(bindings(&tiled),bindings(&ordinary));
        validator.validate(&mut tiled.dxil).unwrap();
        TEST_ON.set(Some(false));assert_eq!(crate::emit::translate(&source).unwrap(),ordinary);
        eprintln!("selected compute validated without GPU: {} ({} -> {} DXIL bytes)",path.display(),ordinary.dxil.len(),tiled.dxil.len());
    }
}

#[cfg(windows)]
fn shader(grid: [u32;3]) -> HostShader {
    let mut s=Shader::new(false);s.threads=Some([4,2,1]);s.user_data=2;
    let c=s.entry;
    let raw=[0,1,2].map(|i|{let i=s.m.i32(i);s.op(c,"groupId.i32",Attr::ReadNone,s.t.i32,94,&[i])});
    let h=s.user_data_handle();let zero=s.m.i32(0);
    let data=s.op(c,"cbufferLoadLegacy.i32",Attr::ReadOnly,s.t.cbuf_ret,59,&[h,zero]);
    let dims=[s.m.extract(c,data,0),s.m.extract(c,data,1)];
    let logical=remap(&mut s,raw,dims);
    let local=s.op(c,"flattenedThreadIdInGroup.i32",Attr::ReadNone,s.t.i32,96,&[]);
    let index=|s:&mut Shader,ids:[V;3]|{
        let [gx,gy,eight]=[grid[0],grid[1],8].map(|v|s.m.i32(v));
        let yz=s.m.bin(c,Bin::Mul,ids[2],gy);let yz=s.m.bin(c,Bin::Add,yz,ids[1]);
        let xyz=s.m.bin(c,Bin::Mul,yz,gx);let xyz=s.m.bin(c,Bin::Add,xyz,ids[0]);
        let threads=s.m.bin(c,Bin::Mul,xyz,eight);s.m.bin(c,Bin::Add,threads,local)
    };
    let original=index(&mut s,raw);let moved=index(&mut s,logical);
    let one=s.m.i32(1);let value=s.m.bin(c,Bin::Add,moved,one);
    let all=s.m.i32(grid.iter().product::<u32>()*8);let order=s.m.bin(c,Bin::Add,original,all);
    let uav=s.root_uav_handle(0);
    for at in [moved,order] {
        let four=s.m.i32(4);let at=s.m.bin(c,Bin::Mul,at,four);
        let undef=s.m.undef(s.t.i32);let mask=s.m.i8(1);
        s.op(c,"rawBufferStore.i32",Attr::NoUnwind,s.t.void,140,&[uav,at,undef,value,undef,undef,undef,mask,four]);
    }
    s.m.terminate(c,Term::Ret);
    HostShader {stage:HwStage::Cs,dxil:s.finish(),user_data:(0..2).map(|i|UserData {index:i,root:RootType::Constants,slot:0,dword:i}).collect(),
        samplers:vec![],static_samplers:vec![],root_cbvs:vec![],root_srvs:vec![],root_uavs:vec![0],
        root_buffer_indices:vec![],root_indexed_views:vec![],ray_queries:Default::default()}
}

#[cfg(windows)]
#[test]
#[ignore = "strict owned WARP process; emitted remap exact coverage/order, zero-grid fallback, partial strips and Z"]
fn emitted_groups_preserve_exact_work_and_zero_grid_keeps_original_order() {
    check_emitted(true);
}

#[cfg(windows)]
#[test]
#[ignore = "tiny explicitly requested RTX4080 process, COMPUTE_TILES_HARDWARE_TEST=1; same bounded exact-coverage cases"]
fn emitted_groups_match_exact_work_on_requested_rtx4080() {
    assert!(std::env::var("DARNER_COMPUTE_TILES_HARDWARE_TEST").is_ok_and(|v|v=="1"));
    assert!(!std::env::var("DARNER_WARP").is_ok_and(|v|v=="1"));
    let (_,name,_)=crate::emit::host::hardware_adapter().expect("hardware required");
    assert!(name.contains("RTX 4080"),"unexpected adapter {name}");
    check_emitted(false);
}

#[cfg(windows)]
fn check_emitted(warp: bool) {
    use crate::emit::host::{Host,Dispatch,Root};
    use windows::{core::Interface,Win32::Graphics::Direct3D12::*};
    let host=Host::new(warp).expect("requested device required");
    let info:ID3D12InfoQueue=host.device.cast().expect("strict validation required");
    let mut ignored=[D3D12_MESSAGE_SEVERITY_WARNING,D3D12_MESSAGE_SEVERITY_INFO,D3D12_MESSAGE_SEVERITY_MESSAGE];
    // SAFETY: the live device copies this retrieval filter; errors remain visible.
    unsafe {info.AddRetrievalFilterEntries(&D3D12_INFO_QUEUE_FILTER {DenyList:D3D12_INFO_QUEUE_FILTER_DESC {
        NumSeverities:ignored.len() as u32,pSeverityList:ignored.as_mut_ptr(),..Default::default()},..Default::default()}).unwrap();}
    let mut validator=crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap();
    let mut native=native(true);validator.validate(&mut native.dxil).unwrap();
    for grid in [[17,3,2],[31,5,1],[32,2,1],[7,3,1]] {
        let mut code=shader(grid);validator.validate(&mut code.dxil).unwrap();
        let (root,pso)=host.compute_pipeline(&code).unwrap();
        let total=grid.iter().product::<u32>()*8;
        for dims in [[0,0],[grid[0],grid[1]],[65536,grid[1]],[grid[0],0]] {
            let output=host.dispatch(&root,&pso,&Dispatch {roots:vec![(0,Root::Constants(dims.to_vec())),(1,Root::Uav(vec![0;(total*2) as usize]))],
                views:&[],samplers:&[],groups:grid}).unwrap();
            assert_eq!(output[0][..total as usize],(1..=total).collect::<Vec<_>>(),"missing/duplicate work: {grid:?} {dims:?}");
            let mut order=Vec::new();
            for z in 0..grid[2] {for y in 0..grid[1] {for x in 0..grid[0] {
                let [a,b,c]=reference([x,y,z],dims);
                for local in 0..8 {order.push(((c*grid[1]+b)*grid[0]+a)*8+local+1);}
            }}}
            assert_eq!(output[0][total as usize..],order,"wrong group order: {grid:?} {dims:?}");
        }
    }
    // SAFETY: read-only diagnostic query after all bounded software dispatches finish.
    assert_eq!(unsafe {info.GetNumStoredMessagesAllowedByRetrievalFilter()},0,"D3D12 validation error");
}
