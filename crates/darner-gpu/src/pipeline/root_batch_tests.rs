//! End-to-end software checks through State::execute_indirect, not just
//! signature/layout construction. The producer writes arguments on the GPU;
//! consumers vary constants and bounded descriptor indices in one recording.
//! The explicitly requested mesh-state fixture uses only a tiny RTX4080 target.
use super::*;
use windows::core::Interface;
use std::sync::atomic::Ordering;
use crate::object::{This, IUNKNOWN, S_OK};
use darner_shader::emit::{RootBufferIndex, UserData, USER_VIEW_BIAS};

fn address(r: This) -> u64 { crate::object::slot::<extern "system" fn(This) -> u64>(r, 0x58)(r) }
fn release(r: This) { crate::object::slot::<extern "system" fn(This) -> u32>(r, 0x10)(r); }

fn view_heap() -> This {
    #[repr(C)]
    struct Heap { kind: u32, count: u32, flags: u32, nodes: u32, place: [u64; 2] }
    let d = Heap { kind: 0, count: 64, flags: 1, nodes: 1, place: [0; 2] };
    let mut heap = std::ptr::null();
    assert_eq!(crate::descriptor::create_heap(std::ptr::null(), (&raw const d).cast(), &IUNKNOWN, &mut heap), S_OK);
    heap
}

fn zero_buffer() -> This {
    let r = crate::resource::test_buffer(256);
    // SAFETY: this test-owned title stand-in covers 256 bytes.
    unsafe { std::ptr::write_bytes(address(r) as *mut u8, 0, 256) };
    r
}

fn wait_pipeline(p: This) {
    let start = std::time::Instant::now();
    while crate::pipeline::host_pipeline(p).is_none() {
        assert!(start.elapsed().as_secs() < 5, "synthetic pipeline did not become ready");
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "owned strict WARP process: COMPUTE_TILING_EXECUTE=1, ROOT_BUFFER_INDICES=1, INDIRECT_ROOTS=1/batch3"]
fn direct_compute_grid_is_restored_before_indirect_and_unbound_followup_dispatches() {
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    assert!(crate::asked_for!("DARNER_COMPUTE_TILING_EXECUTE"));
    let host=host().unwrap();assert!(host.adapter_name().unwrap().1);
    let _:ID3D12InfoQueue=host.device.cast().expect("strict debug layer required");
    let source=r#"
cbuffer User:register(b0){uint offset;uint gx;uint gy;};
cbuffer Index:register(b1,space4){uint outputIndex;};
[numthreads(1,1,1)] void main(uint3 id:SV_GroupID){
    if(any(id))return;
    RWByteAddressBuffer result=ResourceDescriptorHeap[outputIndex];
    result.Store3(offset,uint3(gx,gy,1));
}"#;
    let mut code=crate::hlsl::compile_for("compute-grid-state",source,"main","cs_6_6").unwrap();
    darner_shader::emit::validator::Validator::load(
        darner_shader::emit::validator::Validator::default_path().as_deref()).unwrap().validate(&mut code).unwrap();
    let user=vec![UserData {index:0,slot:2,root:RootType::Constants,dword:0},
        UserData {index:1,slot:0,root:RootType::Other(darner_shader::emit::USER_COMPUTE_GRID_X),dword:0},
        UserData {index:2,slot:0,root:RootType::Other(darner_shader::emit::USER_COMPUTE_GRID_Y),dword:0}];
    let mut shader=super::tests::synthetic_shader("compute",darner_shader::HwStage::Cs,"compute-grid-state",code,
        user,vec![],vec![],vec![],vec![],true);
    Arc::get_mut(&mut shader).unwrap().translated.get_mut().unwrap().as_mut().unwrap().host.root_buffer_indices=
        vec![RootBufferIndex {slot:1,writable:true}];
    let mut p=std::ptr::null();
    assert_eq!(super::super::hand_out(vec![shader],None,None,&IUNKNOWN,&mut p),S_OK);wait_pipeline(p);
    let heap=view_heap();let output=zero_buffer();let args=zero_buffer();
    // SAFETY: owned, live256-byte argument buffer.
    unsafe {std::ptr::copy_nonoverlapping([1u32,1,1].as_ptr(),address(args) as *mut u32,3)};
    let list=host.new_list().unwrap();let mut state=crate::draw::State::default();
    state.set_heaps(&[heap]);state.set_pipeline(p);state.set_view(true,1,address(output));
    let before=crate::draw::compute_tile_counts();
    state.set_constants(true,2,&[0],0);state.dispatch(&list,17,3,1,0);
    list.title_call();state.synced();
    state.set_constants(true,2,&[16],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));
    list.title_call();state.synced();
    state.set_constants(true,2,&[32],0);state.dispatch(&list,18,5,1,0);
    // SAFETY: only the output offset changes. The grid must already be zero,
    // without another State::bind masking a stale direct-dispatch value.
    unsafe {list.list.SetComputeRoot32BitConstant(0,48,0);list.list.Dispatch(1,1,1)};
    list.title_call();state.synced();
    state.set_constants(true,2,&[64],0);state.dispatch(&list,9,1,1,0);
    list.close();assert_eq!(host.log_messages(),None);host.execute(&[&list]);assert_eq!(host.log_messages(),None);
    assert_eq!(crate::draw::compute_tile_counts(),(before.0+2,before.1+51+90));
    // SAFETY: synchronous completion includes the stand-in's copyback.
    unsafe {
        let words=std::slice::from_raw_parts(address(output) as *const u32,64);
        for (row,expected) in [[17,3,1],[0,0,1],[18,5,1],[0,0,1],[0,0,1]].iter().enumerate() {
            assert_eq!(&words[row*4..row*4+3],expected);
            assert_eq!(words[row*4+3],0);
        }
        assert!(words[20..].iter().all(|w|*w==0));
    }
    drop(state);drop(list);for r in [heap,output,args,p]{release(r);}
}

#[test]
#[ignore = "tiny RTX4080-only process: debug/error-abort, INDIRECT_ROOTS=1/batch1; unused IA changes, real boundaries and exact4x4pixels"]
fn mesh_records_ignore_unused_ia_but_keep_pipeline_heap_and_dependency_boundaries() {
    use crate::draw::{VertexView,IndexView};
    use windows::Win32::Foundation::RECT;
    assert!(crate::asked_for!("DARNER_MESH_FUSION_HARDWARE_TEST"));
    assert!(!crate::switch::on("DARNER_D3D12_WARP"));
    assert!(crate::indirect::roots::on());
    let host=host().unwrap();
    let (name,software)=host.adapter_name().unwrap();
    assert!(!software && name.contains("RTX 4080"));
    let _:ID3D12InfoQueue=host.device.cast().expect("strict validation required");
    let compile=|name:&str,source:&str,profile:&str| {
        let mut code=crate::hlsl::compile_for(name,source,"main",profile).unwrap();
        darner_shader::emit::validator::Validator::load(
            darner_shader::emit::validator::Validator::default_path().as_deref()).unwrap().validate(&mut code).unwrap();
        code
    };
    let ms=super::tests::synthetic_shader("mesh",darner_shader::HwStage::Ms,"ia-boundary-ms",
        compile("ia-boundary-ms",r#"
struct Vertex {float4 p:SV_Position;};
[outputtopology("triangle")] [numthreads(32,1,1)]
void main(uint lane:SV_GroupIndex,out vertices Vertex v[3],out indices uint3 t[1]) {
    SetMeshOutputCounts(3,1);
    if(lane<3) v[lane].p=float4(lane==0?float2(-1,-1):lane==1?float2(3,-1):float2(-1,3),0,1);
    if(lane==0)t[0]=uint3(0,1,2);
}"#,"ms_6_6"),vec![],vec![],vec![],vec![],vec![],false);
    let make_pipeline=|variant| {
        let body=if variant {"return colour*0.5;"}else{"return colour;"};
        let source=format!("cbuffer U:register(b0){{float4 colour;}};float4 main():SV_Target{{{body}}}");
        let ps=super::tests::synthetic_shader("pixel",darner_shader::HwStage::Ps,
            if variant {"ia-boundary-ps2"}else{"ia-boundary-ps"},compile("ia-boundary-ps",&source,"ps_6_6"),
            (0..4).map(|i|UserData {index:i,slot:2,root:RootType::Constants,dword:i}).collect(),
            vec![],vec![],vec![],vec![],false);
        let mut g=GraphicsState {topology:D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,..Default::default()};
        g.targets.NumRenderTargets=1;g.targets.RTFormats[0]=DXGI_FORMAT_R8G8B8A8_UNORM;
        g.rasterizer.CullMode=D3D12_CULL_MODE_NONE;g.depth.DepthEnable=false.into();g.depth.StencilEnable=false.into();
        g.blend.RenderTarget[0].BlendEnable=true.into();g.blend.RenderTarget[0].DestBlend=D3D12_BLEND_ONE;
        g.blend.RenderTarget[0].DestBlendAlpha=D3D12_BLEND_ONE;
        let mut p=std::ptr::null();
        assert_eq!(super::super::hand_out(vec![ms.clone(),ps],Some(Box::new(g)),None,&IUNKNOWN,&mut p),S_OK);
        wait_pipeline(p);assert_eq!(crate::pipeline::host_pipeline(p).unwrap().slots,0);p
    };
    let first=make_pipeline(false);
    let pipelines=[first,crate::pipeline::test_alias_of(first),make_pipeline(true)];
    assert_ne!(pipelines[0],pipelines[1]);
    let original=crate::pipeline::host_pipeline(pipelines[0]).unwrap();
    let alias=crate::pipeline::host_pipeline(pipelines[1]).unwrap();
    assert!(std::ptr::eq(original,alias),"fixture must exercise real shared host ownership");
    let original_plan=original.indirect_roots.get(original,10).unwrap();
    // Even identical native PSO/root objects are not enough: a distinct host
    // description has its own token and must retain the conservative boundary.
    let param=D3D12_ROOT_PARAMETER1 {ParameterType:D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous:D3D12_ROOT_PARAMETER1_0 {Constants:D3D12_ROOT_CONSTANTS {ShaderRegister:0,RegisterSpace:0,Num32BitValues:4}},
        ShaderVisibility:D3D12_SHADER_VISIBILITY_PIXEL};
    let separate=HostPipeline {identity:Arc::new(()),indirect_roots:crate::indirect::roots::Plans::new(&[param]),mesh_fusion:None,output_variant:None,
        compute:false,mesh:true,pso:original.pso.clone(),root:original.root.clone(),stages:vec![],slots:0,inputs:vec![],
        rects:false,name:"separate synthetic host description".into(),state:String::new()};
    let weak=Arc::downgrade(&separate.identity);
    let separate_plan=separate.indirect_roots.get(&separate,10).unwrap();
    assert!(!original_plan.matches(&separate));
    let a=crate::indirect::roots::Snapshot::new(original_plan.clone());
    let b=crate::indirect::roots::Snapshot::new(separate_plan.clone());
    assert!(!a.same_fixed(&b));
    drop(b);drop(separate);assert!(weak.upgrade().is_some(),"held plan retains its non-recycled identity");
    drop(separate_plan);assert!(weak.upgrade().is_none());
    let heaps=[view_heap(),view_heap()];
    let args=zero_buffer();let unused=[zero_buffer(),zero_buffer()];
    // SAFETY: owned title stand-in holds the single console mesh group count.
    unsafe {std::ptr::copy_nonoverlapping([1u32,1,1].as_ptr(),address(args) as *mut u32,3)};
    let props=D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,CreationNodeMask:1,VisibleNodeMask:1,..Default::default()};
    let desc=D3D12_RESOURCE_DESC {Dimension:D3D12_RESOURCE_DIMENSION_TEXTURE2D,Width:4,Height:4,DepthOrArraySize:1,MipLevels:1,
        Format:DXGI_FORMAT_R8G8B8A8_UNORM,SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},Flags:D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,..Default::default()};
    let mut target=std::ptr::null();
    assert_eq!(crate::resource::create_committed(std::ptr::null(),(&raw const props).cast(),0,(&raw const desc).cast(),4,
        std::ptr::null(),&crate::resource::PAGEABLE_IIDS[0],&mut target),S_OK);
    let mut record=[0u64;16];let rtv=record.as_mut_ptr() as u64;
    crate::descriptor::create_rtv(std::ptr::null(),target,std::ptr::null(),rtv);
    let copy=crate::resource::host_copy(target).unwrap();
    let list=host.new_list().unwrap();let mut state=crate::draw::State::default();
    state.set_heaps(&[heaps[0]]);state.set_pipeline(pipelines[0]);state.set_targets(&list,&[rtv],0);
    state.set_viewports(&list,&[D3D12_VIEWPORT {Width:4.,Height:4.,MinDepth:0.,MaxDepth:1.,..Default::default()}]);
    state.set_scissors(&list,&[RECT {left:0,top:0,right:4,bottom:4}]);
    let native_rtv:ID3D12DescriptorHeap;
    // SAFETY: descriptors refer to the live4x4target; recorded transitions use
    // its tracked state before any clear or draw.
    unsafe {
        native_rtv=host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {Type:D3D12_DESCRIPTOR_HEAP_TYPE_RTV,NumDescriptors:1,..Default::default()}).unwrap();
        let handle=native_rtv.GetCPUDescriptorHandleForHeapStart();
        host.device.CreateRenderTargetView(&copy.texture,None,handle);
        if let Some((t,before))=list.transition(target,D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32) {
            list.list.ResourceBarrier(&[crate::host::transition(t,D3D12_RESOURCE_STATES(before as i32),D3D12_RESOURCE_STATE_RENDER_TARGET)]);
        }
        list.list.ClearRenderTargetView(handle,&[0.;4],None);
    }
    state.set_constants(false,2,&[0;4],0);
    assert!(state.execute_indirect(&list,(10,12,1),address(args),None));list.flush_indirect();
    let before=crate::indirect::roots::COUNTS[10].load(Ordering::Relaxed);
    let aliases_before=crate::indirect::roots::COUNTS[12].load(Ordering::Relaxed);
    let heaps_before=crate::indirect::roots::COUNTS[13].load(Ordering::Relaxed);
    for (i,colour) in [[0.25f32,0.,0.,0.],[0.,0.25,0.,0.],[0.,0.,0.25,0.]].into_iter().enumerate() {
        // SAFETY: repr(C) views have exactly these integer fields. The supplied
        // addresses name owned256-byte buffers even though this MS uses no IA.
        let (vertex,index)=unsafe {(
            std::mem::transmute::<[u64;2],VertexView>([address(unused[i%2]),256 | ((16+i as u64*16)<<32)]),
            std::mem::transmute::<[u64;2],IndexView>([address(unused[(i+1)%2]),256 | (57u64<<32)]),
        )};
        if i==1 {state.clear_vertex_buffers(0,1);}else{state.set_vertex_buffers(0,&[vertex]);}
        state.set_index_buffer(Some(&index));
        state.set_pipeline(pipelines[i%2]);
        state.set_heaps(&[]);state.set_heaps(&[heaps[0]]);
        state.set_constants(false,2,&colour.map(f32::to_bits),0);
        assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    }
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,3,"unused IA changes split the actual controller");
    assert_eq!(crate::indirect::roots::COUNTS[10].load(Ordering::Relaxed)-before,2);
    assert_eq!(crate::indirect::roots::COUNTS[12].load(Ordering::Relaxed)-aliases_before,2);
    assert_eq!(crate::indirect::roots::COUNTS[13].load(Ordering::Relaxed)-heaps_before,2);
    list.flush_indirect();
    // SAFETY: no rebind; last colour and ordinary roots must have been restored.
    unsafe {list.list.cast::<ID3D12GraphicsCommandList6>().unwrap().DispatchMesh(1,1,1)};
    state.set_constants(false,2,&[0;4],0);
    assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    state.set_pipeline(pipelines[2]);
    assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1,"pipeline change must split");
    state.set_heaps(&[heaps[1]]);
    assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1,"heap change must split");
    list.changed_something();
    assert!(list.indirect_run().as_ref().unwrap().1.is_none(),"dependency change must flush pending work");
    assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1);
    // A synthetic alternative stands in for an already prepared sample-mask
    // pipeline. This checks selection/order, not sample-mask shader semantics.
    list.flush_indirect();
    crate::pipeline::test_masked_variant(pipelines[1],pipelines[2]);
    state.set_pipeline(pipelines[1]);state.set_sample_mask(1);
    state.set_constants(false,2,&[0.25f32,0.,0.,0.].map(f32::to_bits),0);
    for _ in 0..2 {
        state.set_heaps(&[]);state.set_heaps(&[heaps[1]]);
        assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    }
    {
        let held=list.indirect_run();let (run,_)=held.as_ref().unwrap();
        assert_eq!(run.records,2);
        assert_eq!(run.pipeline,crate::pipeline::host_pipeline(pipelines[2]).unwrap().pso.as_raw() as usize,
            "the boundary and actual bind must use the same effective pipeline");
    }
    state.set_sample_mask(u64::MAX);state.set_constants(false,2,&[0;4],0);
    assert!(state.execute_indirect(&list,(10,12,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1,"effective pipeline change must cut the run");
    let back=host.read_back_buffer(1024).unwrap();
    if let Some((t,before))=list.transition(target,D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32) {
        // SAFETY: transition flushes the held run before the target is copied.
        unsafe {list.list.ResourceBarrier(&[crate::host::transition(t,D3D12_RESOURCE_STATES(before as i32),D3D12_RESOURCE_STATE_COPY_SOURCE)])};
    }
    // SAFETY: owned target/readback and bounded4x4footprint; synchronous execute
    // completes all twelve tiny mesh groups before reading the initialized pixels.
    unsafe {
        let src=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&copy.texture),Type:D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {SubresourceIndex:0}};
        let dst=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&back),Type:D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {PlacedFootprint:D3D12_PLACED_SUBRESOURCE_FOOTPRINT {Offset:0,Footprint:D3D12_SUBRESOURCE_FOOTPRINT {
                Format:DXGI_FORMAT_R8G8B8A8_UNORM,Width:4,Height:4,Depth:1,RowPitch:256}}}};
        list.list.CopyTextureRegion(&dst,0,0,0,&src,None);
        list.close();assert_eq!(host.log_messages(),None);host.execute(&[&list]);assert_eq!(host.log_messages(),None);
        let mut mapped=std::ptr::null_mut();back.Map(0,Some(&D3D12_RANGE {Begin:0,End:1024}),Some(&mut mapped)).unwrap();
        let pixels=std::slice::from_raw_parts(mapped.cast::<u8>(),1024);
        for y in 0..4 {for x in 0..4 {assert_eq!(&pixels[y*256+x*4..y*256+x*4+4],&[128,64,128,0]);}}
        back.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
    }
    drop(state);drop(list);drop(copy);drop(native_rtv);
    for r in pipelines.into_iter().chain(heaps).chain([args,target]).chain(unused) {release(r);}
    eprintln!("required mesh IA/alias controller fixture passed: twelve mesh groups, exact4x4pixels, effective pipeline and real boundaries retained");
}

fn pipeline(name: &str, producer: bool) -> This {
    let body = if producer {
        "result.Store3(0, uint3(1,1,1));"
    } else {
        "uint old; result.InterlockedAdd(bias + offset, value + fixedValue + tableBytes, old);"
    };
    let source = format!(r#"
cbuffer User : register(b0) {{ uint value; uint offset; uint bias; uint tableBytes; }};
cbuffer Index : register(b1, space4) {{ uint outputIndex; }};
cbuffer Fixed : register(b3, space1) {{ uint fixedValue; }};
[numthreads(1,1,1)] void main() {{
    RWByteAddressBuffer result = ResourceDescriptorHeap[outputIndex];
    {body}
}}
"#);
    let mut code = crate::hlsl::compile_for(name, &source, "main", "cs_6_6").unwrap();
    darner_shader::emit::validator::Validator::load(
        darner_shader::emit::validator::Validator::default_path().as_deref()).unwrap().validate(&mut code).unwrap();
    let user = if producer { Vec::new() } else { vec![
        UserData { index: 0, slot: 2, root: RootType::Constants, dword: 0 },
        UserData { index: 1, slot: 2, root: RootType::Constants, dword: 1 },
        UserData { index: 2, slot: 1, root: RootType::Other(USER_VIEW_BIAS), dword: 0 },
        UserData { index: 3, slot: 4, root: RootType::Table, dword: 0 },
    ] };
    let mut shader = super::tests::synthetic_shader("compute", darner_shader::HwStage::Cs, name, code,
        user, if producer { vec![] } else { vec![3] }, vec![], vec![], vec![], true);
    Arc::get_mut(&mut shader).unwrap().translated.get_mut().unwrap().as_mut().unwrap().host.root_buffer_indices =
        vec![RootBufferIndex { slot: 1, writable: true }];
    let mut p = std::ptr::null();
    assert_eq!(super::super::hand_out(vec![shader], None, None, &IUNKNOWN, &mut p), S_OK);
    wait_pipeline(p);
    p
}

#[test]
#[ignore = "software-only own process: WARP, debug/error-abort, INDIRECT_ROOTS=1, INDIRECT_BATCH=3"]
fn gpu_arguments_and_varying_roots_survive_grouping_and_followup_dispatch() {
    assert!(crate::switch::on("DARNER_D3D12_WARP"), "software only");
    assert!(crate::indirect::roots::on());
    let host = crate::host::host().unwrap();
    assert!(host.adapter_name().unwrap().1, "actual software adapter required");
    let _: ID3D12InfoQueue = host.device.cast().expect("debug layer required");
    #[repr(C)]
    struct Heap { kind: u32, count: u32, flags: u32, nodes: u32, place: [u64; 2] }
    let d = Heap { kind: 0, count: 64, flags: 1, nodes: 1, place: [0; 2] };
    let mut heap = std::ptr::null();
    assert_eq!(crate::descriptor::create_heap(std::ptr::null(), (&raw const d).cast(), &IUNKNOWN, &mut heap), S_OK);
    let consumer = pipeline("synthetic-root-batch-consumer", false);
    let producer = pipeline("synthetic-root-batch-producer", true);
    let args = crate::resource::test_buffer(256);
    let outputs = [crate::resource::test_buffer(256), crate::resource::test_buffer(256)];
    let fixed = [crate::resource::test_buffer(256), crate::resource::test_buffer(256)];
    // SAFETY: owned 256-byte title stand-ins remain live through completion.
    unsafe {
        std::ptr::write_bytes(address(args) as *mut u8, 0, 256);
        for r in outputs { std::ptr::write_bytes(address(r) as *mut u8, 0, 256); }
        for (r, value) in fixed.into_iter().zip([10u32, 100]) {
            std::ptr::write_bytes(address(r) as *mut u8, 0, 256);
            (address(r) as *mut u32).write(value);
        }
    }
    let list = host.new_list().unwrap();
    let mut state = crate::draw::State::default();
    state.set_heaps(&[heap]);
    let table_base = crate::descriptor::heap(heap).handle(0).unwrap();
    let table_step = (crate::descriptor::heap(heap).handle(1).unwrap() - table_base) as u32;
    state.set_table(true,4,table_base);
    state.set_pipeline(consumer);
    // Prepare both output descriptors and both constant buffers first so
    // their initial refresh boundaries are outside the grouping experiment.
    for (out, cb) in [(0,0), (1,1), (0,0)] {
        state.set_view(true, 1, address(outputs[out]) + 4);
        state.set_view(true, 3, address(fixed[cb]));
        state.set_constants(true, 2, &[0,0], 0);
        assert!(state.bind(&list, crate::pipeline::host_pipeline(consumer).unwrap(), true));
    }
    state.set_pipeline(producer);
    state.set_view(true, 1, address(args));
    state.dispatch(&list, 1, 1, 1, 0);
    list.title_call();
    state.synced();
    state.set_pipeline(consumer);
    state.set_view(true, 3, address(fixed[0]));
    for (row,(out, value, offset)) in [(0,11,0), (0,22,4), (1,33,8)].into_iter().enumerate() {
        state.set_table(true,4,table_base + row as u64 * u64::from(table_step));
        state.set_view(true, 1, address(outputs[out]) + 4);
        state.set_constants(true, 2, &[value, offset], 0);
        assert!(state.execute_indirect(&list, (2,12,1), address(args), None));
    }
    {
        let held = list.indirect_run();
        let (run, held) = held.as_ref().expect("root run");
        assert!(held.as_ref().and_then(|h| h.roots.as_ref()).is_some());
        assert_eq!(run.records, 3, "the actual controller must group the three records");
    }
    list.flush_indirect();
    // No rebinding: proves the custom signature's zeroed constants were restored.
    // SAFETY: the flush restored the last complete software pipeline/bindings.
    unsafe { list.list.Dispatch(1,1,1) };
    list.title_call();
    let second_heap=view_heap();
    let other_output=zero_buffer();
    state.set_table(true,4,table_base);
    state.set_view(true,1,address(outputs[0])+4);
    state.set_constants(true,2,&[5,16],0);
    for _ in 0..2 { assert!(state.execute_indirect(&list,(2,12,1),address(args),None)); }
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,2);
    state.set_heaps(&[second_heap]);
    state.set_table(true,4,crate::descriptor::heap(second_heap).handle(0).unwrap());
    state.set_view(true,1,address(other_output)+4);
    state.set_constants(true,2,&[8,16],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1,"heap changes must end the pending run");
    state.set_heaps(&[heap]);
    state.set_table(true,4,table_base);
    state.set_view(true, 1, address(outputs[0]) + 4);
    state.set_constants(true, 2, &[4,12], 0);
    assert!(state.execute_indirect(&list, (2,12,1), address(args), None));
    state.set_view(true, 3, address(fixed[1]));
    assert!(state.execute_indirect(&list, (2,12,1), address(args), None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records, 1, "a changed fixed CBV must end the run");
    list.close(); // also flushes the last single record
    assert_eq!(host.log_messages(), None);
    host.execute(&[&list]);
    assert_eq!(host.log_messages(), None);
    // SAFETY: synchronous completion includes the title stand-ins' copyback.
    unsafe {
        let a = std::slice::from_raw_parts(address(outputs[0]) as *const u32, 64);
        let b = std::slice::from_raw_parts(address(outputs[1]) as *const u32, 64);
        assert_eq!(&a[..6], &[0,21,32+table_step,0,118,30]);
        assert_eq!(&b[..5], &[0,0,0,86+4*table_step,0]);
        assert_eq!((address(other_output) as *const u32).add(5).read(),18);
        assert!(a[6..].iter().chain(&b[5..]).all(|&v| v == 0));
    }
    // Abandon a closed native recording with a pending held run. Reset must
    // discard it, not attempt ExecuteIndirect on that closed command list.
    let abandoned = host.new_list().unwrap();
    let mut discarded = crate::draw::State::default();
    discarded.set_heaps(&[heap]);discarded.set_pipeline(consumer);
    discarded.set_table(true,4,table_base);
    discarded.set_view(true,1,address(outputs[0])+4);
    discarded.set_view(true,3,address(fixed[0]));
    discarded.set_constants(true,2,&[77,0],0);
    assert!(discarded.execute_indirect(&abandoned,(2,12,1),address(args),None));
    assert!(abandoned.indirect_run().as_ref().and_then(|(_,h)|h.as_ref()).is_some());
    // SAFETY: close only the native list, intentionally bypassing the held-run
    // flush to model an abandoned recording. Nothing from it is submitted.
    unsafe { abandoned.list.Close().unwrap() };
    abandoned.reset();
    assert!(abandoned.indirect_run().is_none());
    abandoned.close();
    assert_eq!(host.log_messages(),None);
    drop(discarded);drop(abandoned);
    drop(state);
    drop(list);
    for r in [args, outputs[0], outputs[1], fixed[0], fixed[1], consumer, producer, heap,second_heap,other_output] { release(r); }
}

#[test]
#[ignore = "software-only own process: WARP/debug/INDIRECT_ROOTS=1; bounded 4MiB scratch exhaustion"]
fn root_capacity_falls_back_to_an_ordinary_execution_without_losing_work() {
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    assert!(crate::indirect::roots::on());
    let host = crate::host::host().unwrap();
    assert!(host.adapter_name().unwrap().1);
    let _: ID3D12InfoQueue = host.device.cast().unwrap();
    let heap = view_heap();
    let p = pipeline("synthetic-root-cap-fallback", false);
    let (args, out, cb) = (zero_buffer(), zero_buffer(), zero_buffer());
    // SAFETY: owned title buffers, kept until synchronous completion.
    unsafe {
        std::ptr::copy_nonoverlapping([1u32,1,1].as_ptr(), address(args) as *mut u32, 3);
        (address(cb) as *mut u32).write(10);
    }
    let (src, data) = host.shared_buffer_own(256).unwrap();
    // SAFETY: valid 256-byte mapping.
    unsafe { std::ptr::copy_nonoverlapping([1u32,1,1].as_ptr(), data.cast(), 3) };
    let list = host.new_list().unwrap();
    list.keep(&src);
    let mut allocated = 0;
    while crate::indirect::open_batch(&list, (1, &src), &[], true, true).is_some() {
        allocated += 1;
        assert!(allocated <= 64, "root scratch exceeded its 4MiB cap");
    }
    assert_eq!(allocated, 64);
    let mut state = crate::draw::State::default();
    state.set_heaps(&[heap]);
    state.set_pipeline(p);
    state.set_table(true,4,crate::descriptor::heap(heap).handle(0).unwrap());
    state.set_view(true, 1, address(out) + 4);
    state.set_view(true, 3, address(cb));
    state.set_constants(true, 2, &[7,0], 0);
    let before = crate::indirect::roots::COUNTS[5].load(Ordering::Relaxed);
    assert!(state.execute_indirect(&list, (2,12,1), address(args), None));
    assert!(crate::indirect::roots::COUNTS[5].load(Ordering::Relaxed) > before);
    list.close();
    assert_eq!(host.log_messages(), None);
    host.execute(&[&list]);
    assert_eq!(host.log_messages(), None);
    // SAFETY: completed readback to the owned title stand-in.
    unsafe { assert_eq!((address(out) as *const u32).add(1).read(), 17) };
    drop(state);
    drop(list);
    for r in [args, out, cb, p, heap] { release(r); }
}

#[test]
#[ignore = "software-only own process: WARP/debug/INDIRECT_ROOTS=1; 4x4 exact graphics output"]
fn grouped_graphics_restore_roots_for_following_native_draw() {
    use windows::Win32::Foundation::RECT;
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    assert!(crate::indirect::roots::on());
    let host = crate::host::host().unwrap();
    assert!(host.adapter_name().unwrap().1);
    let _: ID3D12InfoQueue = host.device.cast().unwrap();
    let compile = |name, code, profile| {
        let mut code = crate::hlsl::compile_for(name, code, "main", profile).unwrap();
        darner_shader::emit::validator::Validator::load(
            darner_shader::emit::validator::Validator::default_path().as_deref()).unwrap().validate(&mut code).unwrap();
        code
    };
    let vs = super::tests::synthetic_shader("vertex", darner_shader::HwStage::Vs, "root-batch-vs",
        compile("root-batch-vs", "float4 main(uint i:SV_VertexID):SV_Position { float2 p=float2((i<<1)&2,i&2);return float4(p*float2(2,-2)+float2(-1,1),0,1); }", "vs_6_6"),
        vec![],vec![],vec![],vec![],vec![],false);
    let mut ps = super::tests::synthetic_shader("pixel", darner_shader::HwStage::Ps, "root-batch-ps",
        compile("root-batch-ps", "cbuffer U:register(b0){float4 colour;}; cbuffer I:register(b1,space3){uint index;}; float4 main():SV_Target {ByteAddressBuffer b=ResourceDescriptorHeap[index];return colour*asfloat(b.Load4(0));}", "ps_6_6"),
        (0..4).map(|i| UserData { index:i,slot:2,root:RootType::Constants,dword:i }).collect(),
        vec![],vec![],vec![],vec![],false);
    Arc::get_mut(&mut ps).unwrap().translated.get_mut().unwrap().as_mut().unwrap().host.root_buffer_indices =
        vec![RootBufferIndex { slot:1,writable:false }];
    let mut g = GraphicsState { topology:D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,..Default::default() };
    g.targets.NumRenderTargets = 1;
    g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
    g.depth.DepthEnable = false.into();
    g.depth.StencilEnable = false.into();
    g.blend.RenderTarget[0].BlendEnable = true.into();
    g.blend.RenderTarget[0].DestBlend = D3D12_BLEND_ONE;
    g.blend.RenderTarget[0].DestBlendAlpha = D3D12_BLEND_ONE;
    let mut p = std::ptr::null();
    assert_eq!(super::super::hand_out(vec![vs,ps], Some(Box::new(g)), None, &IUNKNOWN, &mut p), S_OK);
    wait_pipeline(p);
    let heap_props = D3D12_HEAP_PROPERTIES { Type:D3D12_HEAP_TYPE_DEFAULT,CreationNodeMask:1,VisibleNodeMask:1,..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension:D3D12_RESOURCE_DIMENSION_TEXTURE2D,Width:4,Height:4,
        DepthOrArraySize:1,MipLevels:1,Format:DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},Flags:D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,..Default::default() };
    let mut target = std::ptr::null();
    assert_eq!(crate::resource::create_committed(std::ptr::null(),(&raw const heap_props).cast(),0,
        (&raw const desc).cast(),0x4,std::ptr::null(),&crate::resource::PAGEABLE_IIDS[0],&mut target),S_OK);
    let mut rtv_words = [0u64;16];
    let rtv = rtv_words.as_mut_ptr() as u64;
    crate::descriptor::create_rtv(std::ptr::null(),target,std::ptr::null(),rtv);
    let heap = view_heap();
    let args = zero_buffer();
    let palette = [zero_buffer(),zero_buffer()];
    // SAFETY: owned 256-byte title buffers.
    unsafe {
        std::ptr::copy_nonoverlapping([3u32,1,0,0].as_ptr(),address(args) as *mut u32,4);
        for (r, values) in palette.into_iter().zip([[1f32,0.,0.,0.],[0.,1.,1.,0.]]) {
            std::ptr::copy_nonoverlapping(values.map(f32::to_bits).as_ptr(),address(r) as *mut u32,4);
        }
    }
    let list = host.new_list().unwrap();
    let copy = crate::resource::host_copy(target).unwrap();
    let mut state = crate::draw::State::default();
    state.set_heaps(&[heap]);state.set_pipeline(p);state.set_topology(&list,4);
    state.set_targets(&list,&[rtv],0);
    state.set_viewports(&list,&[D3D12_VIEWPORT {Width:4.,Height:4.,MinDepth:0.,MaxDepth:1.,..Default::default()}]);
    state.set_scissors(&list,&[RECT {left:0,top:0,right:4,bottom:4}]);
    let native_rtv: ID3D12DescriptorHeap;
    let back: ID3D12Resource;
    // SAFETY: all descriptions and resource owners remain live through execution.
    unsafe {
        native_rtv=host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {Type:D3D12_DESCRIPTOR_HEAP_TYPE_RTV,NumDescriptors:1,..Default::default()}).unwrap();
        let handle=native_rtv.GetCPUDescriptorHandleForHeapStart();
        host.device.CreateRenderTargetView(&copy.texture,None,handle);
        if let Some((t,before))=list.transition(target,D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32) {
            list.list.ResourceBarrier(&[crate::host::transition(t,D3D12_RESOURCE_STATES(before as i32),D3D12_RESOURCE_STATE_RENDER_TARGET)]);
        }
        list.list.ClearRenderTargetView(handle,&[0.;4],None);
        let mut rb=None;
        host.device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_READBACK,CreationNodeMask:1,VisibleNodeMask:1,..Default::default()},
            D3D12_HEAP_FLAG_NONE,&D3D12_RESOURCE_DESC {Dimension:D3D12_RESOURCE_DIMENSION_BUFFER,Width:1024,Height:1,DepthOrArraySize:1,MipLevels:1,
            SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},Layout:D3D12_TEXTURE_LAYOUT_ROW_MAJOR,..Default::default()},D3D12_RESOURCE_STATE_COPY_DEST,None,&mut rb).unwrap();
        back=rb.unwrap();
    }
    for r in palette {
        state.set_view(false,1,address(r));state.set_constants(false,2,&[0;4],0);
        assert!(state.execute_indirect(&list,(0,16,1),address(args),None));
        list.flush_indirect();
    }
    for (i, colour) in [(0,[0.25f32,1.,1.,0.]),(1,[0.,0.25,0.,0.]),(1,[0.,0.,0.25,0.])] {
        state.set_view(false,1,address(palette[i]));state.set_constants(false,2,&colour.map(f32::to_bits),0);
        assert!(state.execute_indirect(&list,(0,16,1),address(args),None));
    }
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,3);
    list.flush_indirect();
    // SAFETY: no rebinding: the held draw must have restored its last values.
    unsafe { list.list.DrawInstanced(3,1,0,0) };
    // Even an unindexed vertex draw keeps the existing IA boundary contract.
    // These extra zero-colour draws cannot change the expected target pixels.
    state.set_constants(false,2,&[0;4],0);
    assert!(state.execute_indirect(&list,(0,16,1),address(args),None));
    // SAFETY: repr(C) integer view fields, with a live256-byte title buffer.
    let index=unsafe {std::mem::transmute::<[u64;2],crate::draw::IndexView>([address(args),256|(57u64<<32)])};
    state.set_index_buffer(Some(&index));
    assert!(state.execute_indirect(&list,(0,16,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1,"ordinary graphics must retain IA boundaries");
    state.set_index_buffer(None);
    let title_alias=crate::pipeline::test_alias_of(p);
    state.set_pipeline(title_alias);
    assert!(state.execute_indirect(&list,(0,16,1),address(args),None));
    assert_eq!(list.indirect_run().as_ref().unwrap().0.records,1,"ordinary graphics must retain title pipeline boundaries");
    state.set_pipeline(p);
    state.set_constants(false,2,&[0f32,0.,0.25,0.].map(f32::to_bits),0);
    // Switch to compute and back in the SAME list. Its clamp changes compute
    // state; the next graphics prepare must retain the correct graphics roots.
    let cp=pipeline("synthetic-root-cross-domain",false);
    let ca=zero_buffer();let co=zero_buffer();let cf=zero_buffer();
    // SAFETY: owned title mappings, alive through completion.
    unsafe {
        std::ptr::copy_nonoverlapping([1u32,1,1].as_ptr(),address(ca) as *mut u32,3);
        (address(cf) as *mut u32).write(10);
    }
    state.set_pipeline(cp);state.set_view(true,1,address(co)+4);state.set_view(true,3,address(cf));
    state.set_table(true,4,crate::descriptor::heap(heap).handle(0).unwrap());
    state.set_constants(true,2,&[7,0],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(ca),None));
    state.set_pipeline(p);
    assert!(state.execute_indirect(&list,(0,16,1),address(args),None));
    if let Some((t,before))=list.transition(target,D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32) {
        // SAFETY: tracked target transition, after all draws were flushed.
        unsafe { list.list.ResourceBarrier(&[crate::host::transition(t,D3D12_RESOURCE_STATES(before as i32),D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
    }
    // SAFETY: live target/readback, 4x4 RGBA8 footprint fits the 1024-byte buffer.
    unsafe {
        let dst=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&back),Type:D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {PlacedFootprint:D3D12_PLACED_SUBRESOURCE_FOOTPRINT {Offset:0,Footprint:D3D12_SUBRESOURCE_FOOTPRINT {
                Format:DXGI_FORMAT_R8G8B8A8_UNORM,Width:4,Height:4,Depth:1,RowPitch:256}}}};
        let src=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&copy.texture),Type:D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {SubresourceIndex:0}};
        list.list.CopyTextureRegion(&dst,0,0,0,&src,None);
    }
    list.close();assert_eq!(host.log_messages(),None);host.execute(&[&list]);assert_eq!(host.log_messages(),None);
    // SAFETY: completed readback, row pitch is 256 bytes.
    unsafe {
        let mut mapped=std::ptr::null_mut();back.Map(0,Some(&D3D12_RANGE {Begin:0,End:1024}),Some(&mut mapped)).unwrap();
        let data=std::slice::from_raw_parts(mapped.cast::<u8>(),1024);
        for y in 0..4 { for x in 0..4 { assert_eq!(&data[y*256+x*4..y*256+x*4+4],&[64,64,192,0]); } }
        assert_eq!((address(co) as *const u32).add(1).read(),17);
        back.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
    }
    drop(state);drop(list);drop(copy);drop(native_rtv);
    for r in [p,title_alias,target,heap,args,palette[0],palette[1],cp,ca,co,cf] {release(r);}
}
