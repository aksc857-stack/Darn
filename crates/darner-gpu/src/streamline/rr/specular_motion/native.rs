use super::*;
use crate::host::transition;

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;

const ENTRIES: [&str; 4] = ["ClearHistoryMaps", "mark_queue", "prepare_instances", "merge_motion"];

struct NativePass {
    root: ID3D12RootSignature,
    stages: Vec<ID3D12PipelineState>,
    buffers: [ID3D12Resource; 4],
}

// SAFETY: each evaluation records all scratch accesses on one direct command list.
unsafe impl Sync for NativePass {}
// SAFETY: initialization completes before concurrent callers access the immutable handles.
unsafe impl Send for NativePass {}

#[allow(clippy::too_many_arguments)]
pub(in crate::streamline) fn record_native(
    list: &HostList,
    frames: &[ID3D12Resource; 2],
    current: &History,
    previous: &History,
    primary: &ID3D12Resource,
    view: &View,
    old: &View,
    mvec_scale: [f32; 2],
) -> Result<(ID3D12Resource, ID3D12Resource), String> {
    let render = current.size;
    if render != [1920, 1080] || previous.size != render {
        return Err("native reflection motion requires two 1920x1080 evaluations".into());
    }
    let outputs = current.native_outputs.as_ref().ok_or("missing native motion targets")?;
    let host = crate::host::host().ok_or("no host device")?;
    let device = &host.device;
    static PASS: OnceLock<Result<NativePass, String>> = OnceLock::new();
    let pass = PASS
        .get_or_init(|| {
            let source = include_str!("native_motion.hlsl");
            let mut stages = Vec::with_capacity(ENTRIES.len());
            let mut root = None;
            for entry in ENTRIES {
                let code = crate::hlsl::compile_for("Native specular motion", source, entry, "cs_5_1")
                    .map_err(|e| format!("native reflection {entry}: {e}"))?;
                // SAFETY: each shader has the same root signature and the bytecode is live for both calls.
                unsafe {
                    if root.is_none() {
                        root = Some(
                            device
                                .CreateRootSignature::<ID3D12RootSignature>(0, &code)
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    stages.push(
                        device
                            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                                pRootSignature: std::mem::transmute_copy(root.as_ref().unwrap()),
                                CS: D3D12_SHADER_BYTECODE {
                                    pShaderBytecode: code.as_ptr().cast(),
                                    BytecodeLength: code.len(),
                                },
                                ..Default::default()
                            })
                            .map_err(|e| e.to_string())?,
                    );
                }
            }
            let [Some(queue), Some(used), Some(instances), Some(fault)] =
                [2 * 1920 * 1080, 32768, 32768, 1].map(|words| host.uav_buffer_now(words * 4))
            else {
                return Err("native reflection workspace allocation failed".into());
            };
            Ok(NativePass {
                root: root.unwrap(),
                stages,
                buffers: [queue, used, instances, fault],
            })
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let mut words = [0u32; 60];
    words[..2].copy_from_slice(&render);
    words[4..6].copy_from_slice(&render);
    for (i, camera) in [view, old].into_iter().enumerate() {
        words[12 + 2 * i..14 + 2 * i].copy_from_slice(&camera.scale.map(f32::to_bits));
        for axis in 0..2 {
            words[16 + i * 2 + axis] = (camera.jitter[axis] * render[axis] as f32 * [-0.5, 0.5][axis]).to_bits();
        }
        for axis in 0..3 {
            let offset = 20 + 12 * i + 4 * axis;
            for k in 0..3 {
                words[offset + k] = (camera.view_to_world[axis][k] * [1.0, 1.0, -1.0][axis]).to_bits();
            }
        }
        words[52 + i * 2] = camera.projection[2][2].to_bits();
        words[53 + i * 2] = camera.projection[3][2].to_bits();
    }
    for k in 0..3 {
        let delta = view.position[k] - old.position[k];
        words[44 + k] = (-delta).to_bits();
        words[48 + k] = delta.to_bits();
    }
    for axis in 0..2 {
        words[56 + axis] = (mvec_scale[axis] * render[axis] as f32).to_bits();
    }
    let common = D3D12_RESOURCE_STATE_COMMON;
    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let rest = D3D12_RESOURCE_STATES(convert::STATE as i32);
    // SAFETY: the caller pins both history sets. Each resource starts and ends in its declared rest state.
    unsafe {
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 15,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let at = |i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step };
        for (i, frame) in frames.iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        NumElements: (frame.GetDesc().Width / 4) as u32,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(frame, Some(&desc), at(i));
            crate::barstat::rb(&list.list, &[transition(frame, common, srv)]);
        }
        let textures = [
            &current.depth,
            &previous.depth,
            &current.normal_roughness,
            &previous.normal_roughness,
            primary,
            &current.motion,
            &current.source,
        ];
        for (i, texture) in textures.into_iter().enumerate() {
            device.CreateShaderResourceView(texture, None, at(2 + i));
        }
        for (i, buffer) in pass.buffers.iter().enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        NumElements: (buffer.GetDesc().Width / 4) as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateUnorderedAccessView(buffer, None::<&ID3D12Resource>, Some(&desc), at([9, 10, 11, 14][i]));
            crate::barstat::rb(&list.list, &[transition(buffer, common, uav)]);
        }
        for (i, texture) in outputs.iter().enumerate() {
            device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, at(12 + i));
            crate::barstat::rb(&list.list, &[transition(texture, rest, uav)]);
        }
        list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.list.SetComputeRootSignature(&pass.root);
        list.list.SetComputeRoot32BitConstants(0, 60, words.as_ptr().cast(), 0);
        list.list
            .SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        for (i, (stage, [x, y])) in pass
            .stages
            .iter()
            .zip([[8100, 1], [1125, 2], [256, 1], [240, 135]])
            .enumerate()
        {
            list.list.SetPipelineState(stage);
            list.list.Dispatch(x, y, 1);
            if i < 3 {
                crate::barstat::rb(
                    &list.list,
                    &[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        ..Default::default()
                    }],
                );
            }
        }
        for texture in outputs {
            crate::barstat::rb(&list.list, &[transition(texture, uav, rest)]);
        }
        for buffer in &pass.buffers {
            crate::barstat::rb(&list.list, &[transition(buffer, uav, common)]);
        }
        for frame in frames {
            crate::barstat::rb(&list.list, &[transition(frame, srv, common)]);
        }
        list.keep(primary);
        list.keep(&heap);
    }
    Ok((outputs[0].clone(), outputs[1].clone()))
}
