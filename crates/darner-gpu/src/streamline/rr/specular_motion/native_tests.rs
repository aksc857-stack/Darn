use super::*;
use crate::indirect::tests::WarpHarness;

const SIZE: [u32; 2] = [1920, 1080];
const TEXELS: u64 = SIZE[0] as u64 * SIZE[1] as u64;
const EVALUATION: usize = 128 / 4;
const WORDS: usize = 512 / 4;
const OWNERS: usize = 24_883_712 / 4;
const ARGUMENTS: usize = 33_178_112 / 4;
const GROUPS: usize = 33_178_128 / 4;
const PIXELS: usize = 33_466_128 / 4;
const TLAS: usize = 44_763_296 / 4;
const VERSIONS: usize = 46_860_464 / 4;
const BYTES: u64 = 47_384_768;
const MAGIC: u32 = 0x5252_4854;
const BASE: [f32; 2] = [13.5, -4.0];

fn snapshot(gpu: &WarpHarness, previous: bool) -> (ID3D12Resource, *mut u32) {
    let (buffer, bytes, _) = gpu.upload_buffer(BYTES);
    let mapped = bytes.cast::<u32>();
    let write = |word, data: &[u32]| {
        // SAFETY: the upload buffer holds the full snapshot and the GPU has not used it.
        unsafe { mapped.add(word).copy_from_nonoverlapping(data.as_ptr(), data.len()) };
    };
    let position: f32 = if previous { 0.0 } else { 0.1 };
    let jitter: [f32; 2] = if previous { [-0.25, 0.25] } else { [0.25, -0.25] };
    let [jx, jy] = jitter.map(f32::to_bits);
    let [width, height] = SIZE;
    let forward = 1.0f32.to_bits();
    let clock = if previous { 10 } else { 11 };
    write(0, &[MAGIC, clock, 7, 0, jx, jy, width, height, 1, 25, position.to_bits(), 0, 0, 0, 0, forward, 2]);
    write(EVALUATION, &[MAGIC, clock, clock, 0, 7, 0, jx, jy, width, height, position.to_bits(), 0, 0, 0, 0, forward, 0]);

    let instance = u32::from(previous);
    write(TLAS, &[instance + 1, clock, 0, 1]);
    if previous {
        write(TLAS + 4, &[0; 16]);
    }
    let transform = [1.0, 0.0, 0.0, position, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let descriptor = TLAS + 4 + instance as usize * 16;
    write(descriptor, &transform.map(f32::to_bits));
    write(descriptor + 12, &[0xff00_0000 | clock, 0, 0x1000, 1]);
    write(VERSIONS, &[1, 1, 0, 0, 0x1000, 1, 99, 0]);

    let rays: Vec<_> = if previous {
        (9..14).flat_map(|y| (13..18).map(move |x| ([x, y], [x, y]))).collect()
    } else {
        vec![([12, 12], [15, 11])]
    };
    write(ARGUMENTS, &[1, 1, 1]);
    write(GROUPS, &[(rays.len() as u32) << 27]);
    for (i, ([x, y], [bx, by])) in rays.into_iter().enumerate() {
        write(PIXELS + i, &[x | (y << 16)]);
        let pixel = (y * width + x) as usize;
        write(WORDS + 3 * pixel, &[0x3c00 | ((500 + by * 8) << 16), (instance << 17) | 2, 0x8000_0000 | (5 << 11) | (500 + bx * 8)]);
        write(OWNERS + pixel, &[0x8000_0000]);
    }
    (buffer, mapped)
}

#[test]
fn raw_native_motion_checks_reflected_displacement_and_blas_history_on_warp() {
    let Some(mut gpu) = WarpHarness::new() else { return };
    let (current, _) = snapshot(&gpu, false);
    let (previous, previous_data) = snapshot(&gpu, true);
    let states = [D3D12_RESOURCE_STATES(convert::STATE as i32), D3D12_RESOURCE_STATE_UNORDERED_ACCESS];
    let [rest, uav] = states;
    let size = [24, 24];
    let formats = [DXGI_FORMAT_R32_FLOAT, NORMAL_FORMAT, FORMAT, FORMAT, DXGI_FORMAT_R32_UINT];
    let inputs = formats.map(|format| convert::texture(&gpu.device, size, format).unwrap());
    let outputs = [FORMAT, DXGI_FORMAT_R32_UINT].map(|format| convert::texture(&gpu.device, size, format).unwrap());
    let scratch = [TEXELS * 8, 32768 * 4, 32768 * 4, 4].map(|size| gpu.default_uav(size));
    let stride = u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
    let (readback, mapped, _) = gpu.shared_buffer(2 * stride);

    let mut constants = [0; 60];
    constants[..2].copy_from_slice(&SIZE);
    constants[4..6].copy_from_slice(&SIZE);
    constants[12..20].copy_from_slice(&[1.0f32, 1.0, 1.0, 1.0, 0.25, -0.25, -0.25, 0.25].map(f32::to_bits));
    for index in [20, 25, 30, 32, 37, 42, 53, 55] {
        constants[index] = 1.0f32.to_bits();
    }
    constants[44] = (-0.1f32).to_bits();
    constants[48] = 0.1f32.to_bits();
    constants[56] = 2.0f32.to_bits();
    constants[57] = (-4.0f32).to_bits();

    // SAFETY: descriptors, resources and pipelines stay live through each fence wait.
    unsafe {
        let codes = ENTRIES.map(|entry| crate::hlsl::compile_for("Native motion WARP", include_str!("native_motion.hlsl"), entry, "cs_5_1").unwrap());
        let root: ID3D12RootSignature = gpu.device.CreateRootSignature(0, &codes[0]).unwrap();
        let pipelines: [ID3D12PipelineState; 4] = codes.each_ref().map(|code| gpu.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        }).unwrap());
        let heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 20,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default()
        }).unwrap();
        let clear_heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 5, ..Default::default()
        }).unwrap();
        let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let cpu = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + (i * step) as usize };
        let clear_cpu = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: clear_heap.GetCPUDescriptorHandleForHeapStart().ptr + (i * step) as usize };
        let gpu_handle = |i: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(i * step) };
        let raw_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV {
                NumElements: (BYTES / 4) as u32, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default()
            } },
        };
        gpu.device.CreateShaderResourceView(&current, Some(&raw_srv), cpu(0));
        gpu.device.CreateShaderResourceView(&previous, Some(&raw_srv), cpu(1));
        for (i, input) in [0, 0, 1, 1, 2, 3, 4].into_iter().enumerate() {
            gpu.device.CreateShaderResourceView(&inputs[input], None, cpu(2 + i as u32));
        }
        for (buffer, slot) in scratch.iter().zip([9, 10, 11, 14]) {
            let raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV {
                    NumElements: (buffer.GetDesc().Width / 4) as u32, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default()
                } },
            };
            gpu.device.CreateUnorderedAccessView(buffer, None::<&ID3D12Resource>, Some(&raw_uav), cpu(slot));
        }
        gpu.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        for (i, input) in inputs.iter().enumerate() {
            let index = i as u32;
            gpu.device.CreateUnorderedAccessView(input, None::<&ID3D12Resource>, None, cpu(15 + index));
            gpu.device.CreateUnorderedAccessView(input, None::<&ID3D12Resource>, None, clear_cpu(index));
            gpu.list.ResourceBarrier(&[transition(input, rest, uav)]);
            if i == 4 {
                gpu.list.ClearUnorderedAccessViewUint(gpu_handle(15 + index), clear_cpu(index), input, &[9, 0, 0, 0], &[]);
            } else {
                let values = [[0.2; 4], [0.0, 0.0, 1.0, 0.02], [1.0, 0.25, 0.0, 0.0], [BASE[0], BASE[1], 0.0, 0.0]];
                gpu.list.ClearUnorderedAccessViewFloat(gpu_handle(15 + index), clear_cpu(index), input, &values[i], &[]);
            }
            gpu.list.ResourceBarrier(&[transition(input, uav, rest)]);
        }
        for (i, output) in outputs.iter().enumerate() {
            gpu.device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, None, cpu(12 + i as u32));
        }

        for (generation, reset, binding, expected_source, expected_motion) in [
            (99, 0, 2, 14, [1.75, 0.375]),
            (100, 0, 2, 9, BASE),
            (99, 1, 2, 9, BASE),
            (99, 0, 0, 9, BASE),
        ] {
            previous_data.add(VERSIONS + 6).write(generation);
            previous_data.add(EVALUATION + 16).write(reset);
            previous_data.add(16).write(binding);
            let common = D3D12_RESOURCE_STATE_COMMON;
            let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
            for buffer in &scratch {
                gpu.list.ResourceBarrier(&[transition(buffer, common, uav)]);
            }
            for output in &outputs {
                gpu.list.ResourceBarrier(&[transition(output, rest, uav)]);
            }
            gpu.list.SetDescriptorHeaps(&[Some(heap.clone())]);
            gpu.list.SetComputeRootSignature(&root);
            gpu.list.SetComputeRoot32BitConstants(0, 60, constants.as_ptr().cast(), 0);
            gpu.list.SetComputeRootDescriptorTable(1, gpu_handle(0));
            for (pipeline, [x, y]) in pipelines.iter().zip([[8100, 1], [1, 2], [1, 1], [3, 3]]) {
                gpu.list.SetPipelineState(pipeline);
                gpu.list.Dispatch(x, y, 1);
                gpu.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
            }
            for buffer in &scratch {
                gpu.list.ResourceBarrier(&[transition(buffer, uav, common)]);
            }
            for (i, (output, format)) in outputs.iter().zip([FORMAT, DXGI_FORMAT_R32_UINT]).enumerate() {
                gpu.list.ResourceBarrier(&[transition(output, uav, copy)]);
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(output), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let dest = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: i as u64 * stride,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: 1, Height: 1, Depth: 1, RowPitch: 256 },
                    } },
                };
                let region = D3D12_BOX { left: 12, right: 13, top: 12, bottom: 13, front: 0, back: 1 };
                gpu.list.CopyTextureRegion(&dest, 0, 0, 0, &source, Some(&region));
                gpu.list.ResourceBarrier(&[transition(output, copy, rest)]);
            }
            gpu.submit_and_wait();
            let actual_source = mapped.add(stride as usize).cast::<u32>().read();
            let actual_motion = mapped.cast::<[f32; 2]>().read();
            assert_eq!(actual_source, expected_source, "BLAS generation {generation}, reset {reset}, TLAS binding {binding}");
            for (actual, expected) in actual_motion.into_iter().zip(expected_motion) {
                assert!((actual - expected).abs() < 1e-5, "{actual_motion:?}");
            }
        }
    }
}
