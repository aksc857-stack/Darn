//! Software integration check of argument reuse across actual image writes.
//! GPU-produced arguments, explicit image barriers, a later argument producer,
//! and a recorded buffer copy must all retain their ordering and exact results.
use super::*;
use crate::object::{This, IUNKNOWN, S_OK};
use windows::core::Interface;
use darner_shader::emit::{RootBufferIndex, UserData};
use darner_shader::{HwStage, ResourceType, UsedResource};

fn address(r: This) -> u64 { crate::object::slot::<extern "system" fn(This) -> u64>(r, 0x58)(r) }
fn release(r: This) { crate::object::slot::<extern "system" fn(This) -> u32>(r, 0x10)(r); }

fn pipeline(producer: bool, conservative: bool) -> This {
    let (name, source) = if producer {
        ("texture-batch-argument-producer", r#"
cbuffer U:register(b0) { uint count; };
cbuffer I:register(b1,space4) { uint outputIndex; };
[numthreads(1,1,1)] void main() {
    RWByteAddressBuffer result=ResourceDescriptorHeap[outputIndex];
    result.Store3(0,uint3(count,1,1));
}"#)
    } else {
        ("texture-batch-image-writer", r#"
cbuffer U:register(b0) { uint tableBytes; uint value; uint add; };
[numthreads(1,1,1)] void main(uint3 id:SV_DispatchThreadID) {
    RWTexture2D<uint> result=ResourceDescriptorHeap[tableBytes/32];
    result[id.xy]=add ? result[id.xy]+value : value;
}"#)
    };
    let mut code=crate::hlsl::compile_for(name,source,"main","cs_6_6").unwrap();
    darner_shader::emit::validator::Validator::load(
        darner_shader::emit::validator::Validator::default_path().as_deref()).unwrap().validate(&mut code).unwrap();
    let user=if producer {vec![UserData {index:0,slot:2,root:RootType::Constants,dword:0}]} else {vec![
        UserData {index:0,slot:0,root:RootType::Table,dword:0},
        UserData {index:1,slot:2,root:RootType::Constants,dword:0},
        UserData {index:2,slot:2,root:RootType::Constants,dword:1},
    ]};
    let mut shader=super::tests::synthetic_shader("compute",HwStage::Cs,
        if conservative {"texture-batch-conservative"} else {name},code,user,vec![],vec![],vec![],vec![],producer || conservative);
    let translated=Arc::get_mut(&mut shader).unwrap().translated.get_mut().unwrap().as_mut().unwrap();
    translated.writes=true;
    if producer {
        translated.host.root_buffer_indices=vec![RootBufferIndex {slot:1,writable:true}];
    } else {
        translated.used=vec![UsedResource {kind:ResourceType::Uav,root:RootType::Table,
            table_offset_dwords:0,lower_bound:0,stride:0,dwords:8,user_data:0,slot:0}];
        translated.tables=crate::draw::TablePlan::new(&translated.used,&[]);
    }
    let mut p=std::ptr::null();
    assert_eq!(super::super::hand_out(vec![shader],None,None,&IUNKNOWN,&mut p),S_OK);
    let started=std::time::Instant::now();
    while crate::pipeline::host_pipeline(p).is_none() {
        assert!(started.elapsed().as_secs()<5,"synthetic pipeline must become ready");
        std::thread::yield_now();
    }
    p
}

#[test]
#[ignore = "software-only own process: WARP/debug, INDIRECT_BATCH=1, ROOT_BUFFER_INDICES=1, texture-batch on or off"]
fn texture_dispatches_reuse_arguments_and_buffer_writes_and_copies_invalidate_them() {
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    assert_eq!(crate::draw::batches(),1);
    assert!(!crate::indirect::roots::on());
    let enabled=crate::switch::on("DARNER_INDIRECT_TEXTURE_BATCH");
    let host=host().unwrap();
    assert!(host.adapter_name().unwrap().1,"actual software adapter required");
    let _:ID3D12InfoQueue=host.device.cast().expect("strict debug layer required");
    let producer=pipeline(true,false);
    let consumer=pipeline(false,false);
    let conservative=pipeline(false,true);
    let args=crate::resource::test_buffer(256);
    let replacement=crate::resource::test_buffer(256);
    // SAFETY: these test-owned mappings cover256bytes and remain live to completion.
    unsafe {
        std::ptr::write_bytes(address(args) as *mut u8,0,256);
        std::ptr::write_bytes(address(replacement) as *mut u8,0,256);
        std::ptr::copy_nonoverlapping([3u32,1,1].as_ptr(),address(replacement) as *mut u32,3);
    }
    #[repr(C)]
    struct Heap {kind:u32,count:u32,flags:u32,nodes:u32,place:[u64;2]}
    let heap_desc=Heap {kind:0,count:64,flags:1,nodes:1,place:[0;2]};
    let mut heap=std::ptr::null();
    assert_eq!(crate::descriptor::create_heap(std::ptr::null(),(&raw const heap_desc).cast(),&IUNKNOWN,&mut heap),S_OK);
    let props=D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,CreationNodeMask:1,VisibleNodeMask:1,..Default::default()};
    let desc=D3D12_RESOURCE_DESC {Dimension:D3D12_RESOURCE_DIMENSION_TEXTURE2D,Width:4,Height:1,
        DepthOrArraySize:1,MipLevels:1,Format:DXGI_FORMAT_R32_UINT,SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},
        Flags:D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,..Default::default()};
    let mut target=std::ptr::null();
    assert_eq!(crate::resource::create_committed(std::ptr::null(),(&raw const props).cast(),0,(&raw const desc).cast(),
        8,std::ptr::null(),&crate::resource::PAGEABLE_IIDS[0],&mut target),S_OK);
    let handle=crate::descriptor::heap(heap).handle(0).unwrap();
    crate::descriptor::create_uav(std::ptr::null(),target,std::ptr::null(),std::ptr::null(),handle);
    let texture=crate::resource::host_copy(target).unwrap();
    let list=host.new_list().unwrap();
    let mut state=crate::draw::State::default();
    state.set_heaps(&[heap]);state.set_table(true,0,handle);state.set_pipeline(consumer);
    state.set_constants(true,2,&[0,0],0);state.dispatch(&list,4,1,1,0);
    let image_barrier=|state:&mut crate::draw::State| {
        list.title_call();
        // SAFETY: the texture remains live; preserves the explicit producer/consumer barrier.
        unsafe {list.list.ResourceBarrier(&[crate::host::uav_barrier(&texture.texture)]);}
        state.synced();
    };
    image_barrier(&mut state);
    state.set_pipeline(producer);state.set_view(true,1,address(args));
    state.set_constants(true,2,&[1],0);state.dispatch(&list,1,1,1,0);
    state.set_pipeline(consumer);state.set_constants(true,2,&[1,1],0);
    for _ in 0..3 {
        assert!(state.execute_indirect(&list,(2,12,1),address(args),None));
        image_barrier(&mut state);
    }
    assert_eq!(state.argument_clamps,if enabled {1}else{3},"image writes must not force repeated clamps when enabled");
    // Direct image writes also preserve arguments, but still require their image barrier.
    state.set_constants(true,2,&[7,1],0);state.dispatch(&list,1,1,1,0);image_barrier(&mut state);
    state.set_constants(true,2,&[0,1],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));image_barrier(&mut state);
    assert_eq!(state.argument_clamps,if enabled {1}else{4},"a direct image dispatch must preserve the same batch too");
    state.set_pipeline(producer);state.set_constants(true,2,&[2],0);state.dispatch(&list,1,1,1,0);
    state.set_pipeline(consumer);state.set_constants(true,2,&[10,1],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));image_barrier(&mut state);
    assert_eq!(state.argument_clamps,if enabled {2}else{5},"GPU argument writes must open a new clamp");
    assert!(list.place_copy(address(args) as usize,address(replacement) as usize,12),"use the real recorded-copy path");
    state.copied();
    state.set_constants(true,2,&[100,1],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));image_barrier(&mut state);
    assert_eq!(state.argument_clamps,if enabled {3}else{6},"recorded argument copies must invalidate the batch");
    state.set_pipeline(conservative);state.set_constants(true,2,&[0,1],0);
    state.dispatch(&list,1,1,1,0);image_barrier(&mut state);
    state.set_pipeline(consumer);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));image_barrier(&mut state);
    assert_eq!(state.argument_clamps,if enabled {4}else{7},"unknown/conservative buffer writers must invalidate even if this execution did not change arguments");
    state.clear_state(consumer);state.set_heaps(&[heap]);state.set_table(true,0,handle);
    state.set_constants(true,2,&[0,1],0);
    assert!(state.execute_indirect(&list,(2,12,1),address(args),None));image_barrier(&mut state);
    assert_eq!(state.argument_clamps,if enabled {5}else{8},"ClearState must invalidate the batch");
    let mut back=None;
    // SAFETY: descriptions fit a256-byte row; readback owner lives through completion.
    unsafe {host.device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_READBACK,CreationNodeMask:1,VisibleNodeMask:1,..Default::default()},
        D3D12_HEAP_FLAG_NONE,&D3D12_RESOURCE_DESC {Dimension:D3D12_RESOURCE_DIMENSION_BUFFER,Width:256,Height:1,DepthOrArraySize:1,MipLevels:1,
        SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},Layout:D3D12_TEXTURE_LAYOUT_ROW_MAJOR,..Default::default()},D3D12_RESOURCE_STATE_COPY_DEST,None,&mut back).unwrap();}
    let back:ID3D12Resource=back.unwrap();
    if let Some((r,before))=list.transition(target,D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32) {
        // SAFETY: texture state tracked by the same host list.
        unsafe {list.list.ResourceBarrier(&[crate::host::transition(r,D3D12_RESOURCE_STATES(before as i32),D3D12_RESOURCE_STATE_COPY_SOURCE)]);}
    }
    // SAFETY: the source texture and bounded readback footprint are retained.
    unsafe {
        let from=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&texture.texture),Type:D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {SubresourceIndex:0}};
        let to=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&back),Type:D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {PlacedFootprint:D3D12_PLACED_SUBRESOURCE_FOOTPRINT {Offset:0,Footprint:D3D12_SUBRESOURCE_FOOTPRINT {
                Format:DXGI_FORMAT_R32_UINT,Width:4,Height:1,Depth:1,RowPitch:256}}}};
        list.list.CopyTextureRegion(&to,0,0,0,&from,None);
    }
    list.close();assert_eq!(host.log_messages(),None);host.execute(&[&list]);assert_eq!(host.log_messages(),None);
    // SAFETY: synchronous software completion precedes reading the mapped row.
    unsafe {
        let mut mapped=std::ptr::null_mut();back.Map(0,Some(&D3D12_RANGE {Begin:0,End:16}),Some(&mut mapped)).unwrap();
        assert_eq!(std::slice::from_raw_parts(mapped.cast::<u32>(),4),&[120,110,100,0]);
        back.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
    }
    let next=host.new_list().unwrap();
    state.next_part(&next);
    assert!(state.execute_indirect(&next,(2,12,1),address(args),None));
    assert_eq!(state.argument_clamps,if enabled {6}else{9},"a different recording must not reuse the old list's clamp");
    next.close();assert_eq!(host.log_messages(),None);host.execute(&[&next]);assert_eq!(host.log_messages(),None);
    drop(state);drop(next);drop(list);drop(texture);
    for r in [producer,consumer,conservative,args,replacement,target,heap] {release(r);}
}
