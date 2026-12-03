//! Bounded offscreen fixtures for real dispatch fusion, with synthetic shaders.
//! These do not enable fusion in the renderer. PACK first runs on WARP, without
//! any indirect execution. The opt-in mesh fixture then compares actual pixels
//! on a mesh-capable adapter; ordinary test runs never acquire such an adapter.
use super::*;
use crate::indirect::fusion;
use windows::core::Interface;

fn code(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() }
}

fn compile(name: &str, source: &str, target: &str) -> Vec<u8> {
    let mut bytes = crate::hlsl::compile_for(name,source,"main",target).expect("compile fixture");
    darner_shader::emit::validator::Validator::load(
        darner_shader::emit::validator::Validator::default_path().as_deref())
        .expect("validator required").validate(&mut bytes).expect("validate fixture");
    bytes
}

fn pack_pipeline(host: &crate::host::Host) -> (ID3D12RootSignature,ID3D12PipelineState) {
    let bytes = compile("mesh-fusion-pack",fusion::PACK,"cs_6_0");
    // SAFETY: the compiled helper contains the matching embedded root signature.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0,&bytes).unwrap();
        let pso = host.device.CreateComputePipelineState::<ID3D12PipelineState>(
            &D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature:std::mem::ManuallyDrop::new(Some(root.clone())),
                CS:code(&bytes),..Default::default() }).unwrap();
        (root,pso)
    }
}

fn read_words(buffer: &ID3D12Resource, bytes: usize) -> Vec<u32> {
    // SAFETY: callers have completed the owned recording; the readback allocation
    // covers bytes and remains mapped only while copying its initialized words.
    unsafe {
        let mut mapped=std::ptr::null_mut();
        buffer.Map(0,Some(&D3D12_RANGE {Begin:0,End:bytes}),Some(&mut mapped)).unwrap();
        let words=std::slice::from_raw_parts(mapped.cast::<u32>(),bytes/4).to_vec();
        buffer.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
        words
    }
}

#[test]
#[ignore = "software-only own process, WARP/debug/error-abort; packs bounded synthetic records, executes no mesh work"]
fn fusion_prefix_and_fallback_counts_are_gpu_produced_without_losing_records() {
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    let host=host().expect("software device required");
    assert!(host.adapter_name().unwrap().1);
    let _: ID3D12InfoQueue=host.device.cast().expect("debug validation required");
    let (root,pso)=pack_pipeline(host);
    let cases: Vec<(Vec<[u32;3]>,bool)> = vec![
        (vec![[2,1,1],[0,1,1],[3,1,1],[0,0,0],[1,1,1]],true),
        (vec![[65_534,1,1],[1,1,1]],true),
        (vec![[65_535,1,1],[1,1,1]],false),
        (vec![[u32::MAX,1,1],[u32::MAX,1,1]],false),
        (vec![[2,2,1],[1,1,1]],false),
        (vec![[5,0,1],[9,1,0]],true),
        (vec![[1,1,1]],false),
        ((0..128).map(|i| [i%5,1,1]).collect(),true),
    ];
    for (counts,valid) in cases {
        let words=64u32;
        let stride=crate::indirect::batch::ROOT_SLOT;
        let len=u64::from(stride)*counts.len() as u64;
        assert!(fusion::source_end(0,stride,words,counts.len() as u32,len).is_some());
        let (source,mapped)=host.upload_buffer(len).unwrap();
        // SAFETY: every source word is initialized inside the owned upload range.
        unsafe {
            std::ptr::write_bytes(mapped,0,len as usize);
            for (i,count) in counts.iter().enumerate() {
                let row=mapped.add(i*stride as usize).cast::<u32>();
                for n in 0..64 { row.add(n).write(0xa000_0000 | ((i as u32)<<8) | n as u32); }
                std::ptr::copy_nonoverlapping(count.as_ptr(),row.add(words as usize),3);
            }
        }
        let output=host.uav_buffer(u64::from(fusion::BYTES)).unwrap();
        let back=host.read_back_buffer(u64::from(fusion::BYTES)).unwrap();
        let list=host.new_list().unwrap();
        // SAFETY: checked source extent, four root constants, bounded 128-row
        // helper and owned resources remain live until synchronous completion.
        unsafe {
            list.list.ResourceBarrier(&[crate::host::transition(&output,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.list.SetPipelineState(&pso);list.list.SetComputeRootSignature(&root);
            let config=[0,stride,words,counts.len() as u32];
            list.list.SetComputeRoot32BitConstants(0,4,config.as_ptr().cast(),0);
            list.list.SetComputeRootShaderResourceView(1,source.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(2,output.GetGPUVirtualAddress());
            list.list.Dispatch(1,1,1);
            list.list.ResourceBarrier(&[crate::host::transition(&output,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(&back,0,&output,0,u64::from(fusion::BYTES));
        }
        list.close();assert_eq!(host.log_messages(),None);
        host.execute(&[&list]);assert_eq!(host.log_messages(),None);
        let out=read_words(&back,fusion::BYTES as usize);
        let total: u64=counts.iter().map(|c| if c[1]==0 || c[2]==0 {0} else {u64::from(c[0])}).sum();
        assert_eq!(&out[..6],&[if valid {total as u32}else{0},1,1,
            u32::from(valid && total>0),if valid {0}else{counts.len() as u32},counts.len() as u32]);
        if valid {
            let mut end=0;
            for (i,c) in counts.iter().enumerate() {
                if c[1]!=0 && c[2]!=0 {end+=c[0];}
                assert_eq!(out[fusion::PREFIX_AT as usize/4+i],end);
            }
            assert!(end<=fusion::MAX_GROUPS);
        }
    }
    eprintln!("required fusion packing fixture executed on software; eight cases, no mesh dispatch");
}

const COMMON: &str = r#"
cbuffer Control : register(b0) { uint sourceRow; uint rowCount; };
cbuffer Words : register(b1) { uint4 meshWords; uint4 pixelWords; uint paletteIndex; };
ByteAddressBuffer rows : register(t0);
ByteAddressBuffer prefix : register(t1);
struct Vertex { float4 p : SV_Position; };
struct Primitive { nointerpolation uint row : DARNER_ROW; nointerpolation uint group : DARNER_GROUP; };
uint word(uint row, uint n) {
#if FUSED
    return rows.Load(row * 288 + n * 4);
#else
    return n < 4 ? meshWords[n] : n < 8 ? pixelWords[n-4] : paletteIndex;
#endif
}
"#;

const MESH: &str = r#"
[outputtopology("triangle")] [numthreads(32,1,1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex,
          out vertices Vertex v[3], out indices uint3 triangles[1], out primitives Primitive p[1]) {
    SetMeshOutputCounts(3,1);
    uint row = sourceRow;
    uint originalGroup = group.x;
#if FUSED
    uint lo=0, hi=rowCount;
    // Upper bound skips empty rows, including leading and trailing empty rows.
    [unroll] for (uint step=0;step<8;++step) {
        if (lo<hi) {
            uint mid=(lo+hi)/2;
            if (group.x < prefix.Load(64+mid*4)) hi=mid; else lo=mid+1;
        }
    }
    row=lo;
    originalGroup-=row==0 ? 0 : prefix.Load(64+(row-1)*4);
#endif
    if (lane<3) {
        float2 corner = lane==0 ? float2(-1,-1) : lane==1 ? float2(3,-1) : float2(-1,3);
        float2 offset=asfloat(uint2(word(row,0),word(row,1)));
        float shift=originalGroup*asfloat(word(row,2));
        v[lane].p=float4(corner+offset+float2(shift,0),asfloat(word(row,3)),1);
    }
    if (lane==0) {
        triangles[0]=uint3(0,1,2);
        p[0].row=row;p[0].group=originalGroup;
    }
}
"#;

const PIXEL: &str = r#"
float4 main(Vertex v, Primitive p) : SV_Target {
#if FUSED
    uint row=p.row;
#else
    uint row=sourceRow;
#endif
    uint slot=word(row,8);
    ByteAddressBuffer palette=ResourceDescriptorHeap[NonUniformResourceIndex(slot)];
    precise float4 colour=asfloat(uint4(word(row,4),word(row,5),word(row,6),word(row,7)));
    precise float4 scale=asfloat(palette.Load4(0));
    // Derivatives operate on the original primitive's quad, including helpers.
    precise float extra=(ddx(v.p.x)+ddy(v.p.y))*0.015625 + p.group*0.0078125;
    return float4(colour.rgb*scale.rgb+extra,0.5);
}
"#;

fn shader_pair(fused: bool) -> (Vec<u8>,Vec<u8>) {
    let header=format!("#define FUSED {}\n{COMMON}\n",u8::from(fused));
    (compile("fusion-ms",&(header.clone()+MESH),"ms_6_6"),
     compile("fusion-ps",&(header+PIXEL),"ps_6_6"))
}

#[test]
#[ignore = "CPU-only own process with DXC and validator; no device acquisition"]
fn both_mesh_transport_variants_validate_without_a_device() {
    for fused in [false,true] {
        let (ms,ps)=shader_pair(fused);
        assert!(!ms.is_empty() && !ps.is_empty());
    }
    eprintln!("four mesh/pixel transport modules compiled and validated, no device acquired");
}

fn fixture_root(host: &crate::host::Host) -> ID3D12RootSignature {
    let constants=|register,n| D3D12_ROOT_PARAMETER1 {
        ParameterType:D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous:D3D12_ROOT_PARAMETER1_0 {Constants:D3D12_ROOT_CONSTANTS {ShaderRegister:register,RegisterSpace:0,Num32BitValues:n}},
        ShaderVisibility:D3D12_SHADER_VISIBILITY_ALL,
    };
    let srv=|register| D3D12_ROOT_PARAMETER1 {
        ParameterType:D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous:D3D12_ROOT_PARAMETER1_0 {Descriptor:D3D12_ROOT_DESCRIPTOR1 {
            ShaderRegister:register,RegisterSpace:0,Flags:D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE}},
        ShaderVisibility:if register==1 {D3D12_SHADER_VISIBILITY_MESH}else{D3D12_SHADER_VISIBILITY_ALL},
    };
    root_signature(&host.device,&[constants(0,2),constants(1,9),srv(0),srv(1)],&[],false).unwrap().0
}

#[test]
#[ignore = "tiny hardware-only own process: MESH_FUSION_HARDWARE_TEST=1, debug/error-abort; two 16x16 targets, 12 mesh groups each"]
fn fused_mesh_matches_separate_draws_with_varying_roots_and_ordered_blending() {
    use windows::Win32::Foundation::RECT;
    assert!(crate::asked_for!("DARNER_MESH_FUSION_HARDWARE_TEST"));
    assert!(!crate::switch::on("DARNER_D3D12_WARP"));
    let host=host().expect("explicit hardware fixture requires device");
    let (name,software)=host.adapter_name().unwrap();
    assert!(!software && name.contains("RTX 4080"),"fixture restricted to the profiled adapter: {name}");
    assert!(host.mesh_shaders(),"mesh shader support required");
    let _: ID3D12InfoQueue=host.device.cast().expect("debug validation required");
    let (ordinary_ms,ordinary_ps)=shader_pair(false);
    let (fused_ms,fused_ps)=shader_pair(true);
    let root=fixture_root(host);
    let mut g=GraphicsState::default();
    g.targets.NumRenderTargets=1;g.targets.RTFormats[0]=DXGI_FORMAT_R32G32B32A32_FLOAT;
    g.rasterizer.CullMode=D3D12_CULL_MODE_NONE;
    g.depth.DepthEnable=false.into();g.depth.StencilEnable=false.into();
    g.blend.RenderTarget[0].BlendEnable=true.into();
    g.blend.RenderTarget[0].SrcBlend=D3D12_BLEND_SRC_ALPHA;
    g.blend.RenderTarget[0].DestBlend=D3D12_BLEND_INV_SRC_ALPHA;
    let ordinary_name=format!("synthetic-fusion-ordinary-{}-{}",blake3::hash(&ordinary_ms),blake3::hash(&ordinary_ps));
    let fused_name=format!("synthetic-fusion-fused-{}-{}",blake3::hash(&fused_ms),blake3::hash(&fused_ps));
    let ordinary=mesh_pipeline(&host.device,&root,code(&ordinary_ms),code(&ordinary_ps),&g,false,&ordinary_name).unwrap();
    let fused=mesh_pipeline(&host.device,&root,code(&fused_ms),code(&fused_ps),&g,false,&fused_name).unwrap();
    // Leading, interior and trailing empty rows; repeated roots and alternating
    // descriptors; varying original GroupID and noncommutative blending.
    let groups=[0u32,3,0,2,1,0,4,2,0];
    assert_eq!(groups.iter().sum::<u32>(),12);
    let len=groups.len()*crate::indirect::batch::ROOT_SLOT as usize;
    let (rows,mapped)=host.upload_buffer(len as u64).unwrap();
    let mut constants=Vec::<[u32;9]>::new();
    for i in 0..groups.len() {
        let mut c=[0u32;9];
        c[..8].copy_from_slice(&[
            (i%3) as f32*0.0625,(i%2) as f32*0.0625,0.0625,0.5,
            (i%3+1) as f32*0.125,(i%4+1) as f32*0.125,(i%2+1) as f32*0.125,0.5,
        ].map(f32::to_bits));
        c[8]=(i%2) as u32;constants.push(c);
    }
    // SAFETY: every row and padding byte is initialized before GPU submission.
    unsafe {
        std::ptr::write_bytes(mapped,0,len);
        for (i,c) in constants.iter().enumerate() {
            let row=mapped.add(i*crate::indirect::batch::ROOT_SLOT as usize).cast::<u32>();
            std::ptr::copy_nonoverlapping(c.as_ptr(),row,9);
            std::ptr::copy_nonoverlapping([groups[i],1,1].as_ptr(),row.add(9),3);
        }
    }
    assert!(fusion::source_end(0,crate::indirect::batch::ROOT_SLOT,9,groups.len() as u32,len as u64).is_some());
    let packed=host.uav_buffer(u64::from(fusion::BYTES)).unwrap();
    let pack_back=host.read_back_buffer(u64::from(fusion::BYTES)).unwrap();
    let (pack_root,pack_pso)=pack_pipeline(host);
    let (palette,palette_data)=host.upload_buffer(32).unwrap();
    // SAFETY: the 32-byte upload is owned until both comparisons complete.
    unsafe { std::ptr::copy_nonoverlapping([1f32,0.5,0.25,1.,0.25,1.,0.5,1.].as_ptr().cast::<u8>(),palette_data,32) };
    let views: ID3D12DescriptorHeap;
    let samplers: ID3D12DescriptorHeap;
    let rtvs: ID3D12DescriptorHeap;
    let mut targets=Vec::<ID3D12Resource>::new();
    let mut backs=Vec::new();
    // SAFETY: native descriptors refer to live synthetic resources. Two bounded
    // raw palette views and two 16x16 targets, no window or swap chain.
    unsafe {
        views=host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {Type:D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors:2,Flags:D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,..Default::default()}).unwrap();
        // The production root builder enables both directly indexed heap flags.
        // D3D12 requires both heaps bound, even though this fixture samples none.
        samplers=host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {Type:D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            NumDescriptors:1,Flags:D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,..Default::default()}).unwrap();
        host.device.CreateSampler(&D3D12_SAMPLER_DESC {Filter:D3D12_FILTER_MIN_MAG_MIP_POINT,
            AddressU:D3D12_TEXTURE_ADDRESS_MODE_CLAMP,AddressV:D3D12_TEXTURE_ADDRESS_MODE_CLAMP,AddressW:D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxAnisotropy:1,ComparisonFunc:D3D12_COMPARISON_FUNC_ALWAYS,MaxLOD:f32::MAX,..Default::default()},samplers.GetCPUDescriptorHandleForHeapStart());
        let step=host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        for i in 0..2 {
            let view=D3D12_SHADER_RESOURCE_VIEW_DESC {Format:DXGI_FORMAT_R32_TYPELESS,
                ViewDimension:D3D12_SRV_DIMENSION_BUFFER,Shader4ComponentMapping:D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous:D3D12_SHADER_RESOURCE_VIEW_DESC_0 {Buffer:D3D12_BUFFER_SRV {FirstElement:i*4,NumElements:4,
                    StructureByteStride:0,Flags:D3D12_BUFFER_SRV_FLAG_RAW}}};
            host.device.CreateShaderResourceView(&palette,Some(&view),D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr:views.GetCPUDescriptorHandleForHeapStart().ptr+i as usize*step});
        }
        rtvs=host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {Type:D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors:2,..Default::default()}).unwrap();
        let step=host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        for i in 0..2 {
            let mut target=None;
            host.device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,..Default::default()},
                D3D12_HEAP_FLAG_NONE,&D3D12_RESOURCE_DESC {Dimension:D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width:16,Height:16,DepthOrArraySize:1,MipLevels:1,Format:DXGI_FORMAT_R32G32B32A32_FLOAT,
                    SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},Flags:D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,..Default::default()},
                D3D12_RESOURCE_STATE_RENDER_TARGET,None,&mut target).unwrap();
            let target: ID3D12Resource=target.unwrap();
            host.device.CreateRenderTargetView(&target,None,D3D12_CPU_DESCRIPTOR_HANDLE {ptr:rtvs.GetCPUDescriptorHandleForHeapStart().ptr+i*step});
            targets.push(target);backs.push(host.read_back_buffer(4096).unwrap());
        }
    }
    let list=host.new_list().unwrap();
    let list6: ID3D12GraphicsCommandList6=list.list.cast().unwrap();
    let signature: ID3D12CommandSignature;
    // SAFETY: the compute helper has checked bounds, all graphics resources and
    // descriptors stay alive, and only 24 mesh workgroups are executed in total.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(&packed,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.list.SetPipelineState(&pack_pso);list.list.SetComputeRootSignature(&pack_root);
        list.list.SetComputeRoot32BitConstants(0,4,[0,crate::indirect::batch::ROOT_SLOT,9,groups.len() as u32].as_ptr().cast(),0);
        list.list.SetComputeRootShaderResourceView(1,rows.GetGPUVirtualAddress());
        list.list.SetComputeRootUnorderedAccessView(2,packed.GetGPUVirtualAddress());
        list.list.Dispatch(1,1,1);
        let readable=D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT|D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        list.list.ResourceBarrier(&[crate::host::transition(&packed,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,readable)]);
        let arg=D3D12_INDIRECT_ARGUMENT_DESC {Type:D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,..Default::default()};
        let mut made=None;
        host.device.CreateCommandSignature(&D3D12_COMMAND_SIGNATURE_DESC {ByteStride:12,NumArgumentDescs:1,pArgumentDescs:&arg,NodeMask:0},None,&mut made).unwrap();
        signature=made.unwrap();
        list.list.SetDescriptorHeaps(&[Some(views.clone()),Some(samplers.clone())]);
        list.list.SetGraphicsRootSignature(&root);
        list.list.SetGraphicsRootShaderResourceView(2,rows.GetGPUVirtualAddress());
        list.list.SetGraphicsRootShaderResourceView(3,packed.GetGPUVirtualAddress());
        list.list.RSSetViewports(&[D3D12_VIEWPORT {Width:16.,Height:16.,MinDepth:0.,MaxDepth:1.,..Default::default()}]);
        list.list.RSSetScissorRects(&[RECT {left:0,top:0,right:16,bottom:16}]);
        let step=host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        for i in 0..2 {
            let handle=D3D12_CPU_DESCRIPTOR_HANDLE {ptr:rtvs.GetCPUDescriptorHandleForHeapStart().ptr+i*step};
            list.list.OMSetRenderTargets(1,Some(&handle),true,None);
            list.list.ClearRenderTargetView(handle,&[0.;4],None);
            list.list.SetPipelineState(if i==0 {&ordinary}else{&fused});
            if i==0 {
                for (row,c) in constants.iter().enumerate() {
                    list.list.SetGraphicsRoot32BitConstants(0,2,[row as u32,groups.len() as u32].as_ptr().cast(),0);
                    list.list.SetGraphicsRoot32BitConstants(1,9,c.as_ptr().cast(),0);
                    list6.DispatchMesh(groups[row],1,1);
                }
            } else {
                list.list.SetGraphicsRoot32BitConstants(0,2,[0,groups.len() as u32].as_ptr().cast(),0);
                // Deliberately poison ordinary roots: a fused shader must read
                // the original row's words, never the last bound draw's values.
                list.list.SetGraphicsRoot32BitConstants(1,9,[0u32;9].as_ptr().cast(),0);
                list.list.ExecuteIndirect(&signature,1,&packed,0,&packed,12);
            }
            list.list.ResourceBarrier(&[crate::host::transition(&targets[i],D3D12_RESOURCE_STATE_RENDER_TARGET,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let src=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&targets[i]),Type:D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {SubresourceIndex:0}};
            let dst=D3D12_TEXTURE_COPY_LOCATION {pResource:std::mem::transmute_copy(&backs[i]),Type:D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous:D3D12_TEXTURE_COPY_LOCATION_0 {PlacedFootprint:D3D12_PLACED_SUBRESOURCE_FOOTPRINT {Offset:0,
                    Footprint:D3D12_SUBRESOURCE_FOOTPRINT {Format:DXGI_FORMAT_R32G32B32A32_FLOAT,Width:16,Height:16,Depth:1,RowPitch:256}}}};
            list.list.CopyTextureRegion(&dst,0,0,0,&src,None);
        }
        list.list.ResourceBarrier(&[crate::host::transition(&packed,readable,D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyBufferRegion(&pack_back,0,&packed,0,u64::from(fusion::BYTES));
    }
    list.close();assert_eq!(host.log_messages(),None);
    host.execute(&[&list]);assert_eq!(host.log_messages(),None);
    let a=read_words(&backs[0],4096);let b=read_words(&backs[1],4096);
    assert!(a.chunks_exact(4).filter(|pixel|pixel[3]!=0).count()>150,"fixture must shade substantial target coverage");
    assert!(a.iter().copied().map(f32::from_bits).all(f32::is_finite));
    assert_eq!(a,b,"ordered fusion must preserve every output bit");
    assert_eq!(&read_words(&pack_back,fusion::BYTES as usize)[..6],&[12,1,1,1,0,9]);
    eprintln!("required hardware fusion fixture passed: {name}, 24 total mesh groups, two 16x16 targets, exact RGBA32F match");
}
