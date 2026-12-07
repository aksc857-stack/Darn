use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;
use windows::core::Interface;

use crate::descriptor::{self, View as Descriptor};
use crate::host::{HostList, transition, uav_barrier};
use crate::resource;

const SIZE: [u32; 2] = [1920, 1080];
const TEXELS: u64 = SIZE[0] as u64 * SIZE[1] as u64;
const OWNER_PITCH: u32 = SIZE[0] * 4;
const MAX_INSTANCES: u32 = 32768;
const TLAS_BYTES: u64 = 16 + MAX_INSTANCES as u64 * 64;
const BLAS_BYTES: u64 = 16 + 32768 * 16;
const GROUP_BYTES: u64 = 4 * 72_000;
const PIXEL_BYTES: u64 = 4 * 2_300_000;

const PRODUCER: u64 = 0;
const EVALUATION: u64 = 128;
const WORDS: u64 = 512;
const OWNERS: u64 = WORDS + TEXELS * 12;
const ARGUMENTS: u64 = OWNERS + TEXELS * 4;
const GROUPS: u64 = ARGUMENTS + 16;
const PIXELS: u64 = GROUPS + GROUP_BYTES;
const TLAS0: u64 = PIXELS + PIXEL_BYTES;
const TLAS1: u64 = TLAS0 + TLAS_BYTES;
const BLAS: u64 = TLAS1 + TLAS_BYTES;
const TOTAL_BYTES: u64 = BLAS + BLAS_BYTES;
const MAGIC: u32 = 0x5252_4854;
const SUBMITTED_TLAS: u32 = 2;
const COMMON: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;
const COPY_SOURCE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
const COPY_DEST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;

const _: () = {
    assert!(OWNERS.is_multiple_of(512) && OWNER_PITCH.is_multiple_of(256));
    assert!(TOTAL_BYTES <= u32::MAX as u64);
};

struct Pool {
    mailbox: ID3D12Resource,
    history: [ID3D12Resource; 2],
}

struct SidecarCopy {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

// SAFETY: the root signature and pipeline are immutable, free-threaded D3D12 objects.
unsafe impl Send for SidecarCopy {}
// SAFETY: callers record commands on their own lists.
unsafe impl Sync for SidecarCopy {}

impl SidecarCopy {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let code = crate::hlsl::compile_compute("Submitted reflection TLAS sidecars", include_str!("native_sidecars.hlsl"))?;
        // SAFETY: the shader bytecode contains the root signature and stays live for both calls.
        unsafe {
            let root = device.CreateRootSignature::<ID3D12RootSignature>(0, &code)?;
            let pipeline = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            Ok(Self { root, pipeline })
        }
    }
}

static POOL: OnceLock<Option<Pool>> = OnceLock::new();
static SIDECAR_COPY: OnceLock<Option<SidecarCopy>> = OnceLock::new();

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        super::asked()
            && crate::asked_for!("DARNER_DIAG_RR_RIGID_STATIC")
            && crate::asked_for!("DARNER_RR_FULL_GRID")
            && std::env::var_os("DARNER_RR_OPAQUE_SSR").is_some_and(|value| value == "0")
    })
}

fn pool() -> Option<&'static Pool> {
    POOL.get_or_init(|| {
        let host = crate::host::host()?;
        Some(Pool {
            mailbox: host.uav_buffer_now(TOTAL_BYTES)?,
            history: [host.uav_buffer_now(TOTAL_BYTES)?, host.uav_buffer_now(TOTAL_BYTES)?],
        })
    }).as_ref()
}

fn write(list: &ID3D12GraphicsCommandList2, buffer: &ID3D12Resource, offset: u64, values: &[u32; 16]) {
    // SAFETY: the caller records the copy destination transition and supplies the metadata range.
    unsafe {
        let base = buffer.GetGPUVirtualAddress() + offset;
        let words = std::array::from_fn::<_, 16, _>(|index| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: base + 4 * index as u64, Value: values[index],
        });
        list.WriteBufferImmediate(words.len() as u32, words.as_ptr(), None);
    }
}

pub(crate) fn record(
    list: &HostList, scene: u64, reflections: u64, arguments: &ID3D12Resource, at: u64,
    sidecars: Option<[D3D12_GPU_DESCRIPTOR_HANDLE; 2]>,
) -> Option<()> {
    let Descriptor::Shader(depth, _) = descriptor::view(scene + 752 * 4)? else { return None };
    let depth = resource::made_copy(depth as crate::object::This)?;
    let Descriptor::Unordered(owner, _, _) = descriptor::view(reflections + 160 * 4)? else { return None };
    let Descriptor::Unordered(radiance, _, _) = descriptor::view(reflections + 136 * 4)? else { return None };
    let owner_copy = resource::made_copy(owner as crate::object::This)?;
    let radiance_copy = resource::made_copy(radiance as crate::object::This)?;
    // SAFETY: the title descriptors name live resources.
    let [depth_desc, owner_desc, radiance_desc] = [&depth.texture, &owner_copy.texture, &radiance_copy.texture].map(|r| unsafe { r.GetDesc() });
    if [depth_desc, owner_desc, radiance_desc].into_iter().any(|desc| {
        desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Width != u64::from(SIZE[0]) || desc.Height != SIZE[1]
            || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1
    }) || owner_desc.Format != DXGI_FORMAT_R32_UINT {
        return None;
    }
    let pool = pool()?;
    let mailbox = &pool.mailbox;
    let cmd = &list.list;
    let list2 = cmd.cast::<ID3D12GraphicsCommandList2>().ok()?;
    list.note_rr_native_history();
    // SAFETY: the marker lies inside the mailbox, which rests in COMMON.
    unsafe {
        crate::barstat::rb(cmd, &[transition(mailbox, COMMON, COPY_DEST)]);
        super::hit::write(&list2, mailbox, PRODUCER, &[0]);
        crate::barstat::rb(cmd, &[transition(mailbox, COPY_DEST, COMMON)]);
    }
    list.keep(mailbox);
    let handles = sidecars.filter(|handles| handles.iter().all(|handle| handle.ptr != 0))?;
    let copy_pass = SIDECAR_COPY.get_or_init(|| {
        SidecarCopy::new(&crate::host::host()?.device)
            .inspect_err(|error| tracing::warn!(%error, "RR native TLAS sidecar copy failed"))
            .ok()
    }).as_ref()?;
    let Descriptor::Constant(view, 480) = descriptor::view(reflections + 168 * 4)? else { return None };
    let mut constants = [0; 480];
    if !crate::host::read_into(view as *const u8, &mut constants) {
        return None;
    }
    let view = super::View::of_constants(&constants)?;
    let [Some(words), Some(groups), Some(pixels)] = [(128, TEXELS * 12, true), (16, GROUP_BYTES, false), (24, PIXEL_BYTES, false)]
        .map(|(slot, extent, unordered)| {
            let view = descriptor::view(reflections + slot * 4)?;
            let (copy, address, bytes) = descriptor::host::buffer_copy(&view)?;
            let count = match view {
                Descriptor::Unordered(_, _, Some(words)) if unordered => {
                    let desc = descriptor::host::uav_desc(&words);
                    if desc.ViewDimension != D3D12_UAV_DIMENSION_BUFFER { return None; }
                    // SAFETY: the descriptor names a buffer view.
                    unsafe { desc.Anonymous.Buffer.NumElements }
                }
                Descriptor::Shader(_, Some(words)) if !unordered && words[1] == D3D12_SRV_DIMENSION_BUFFER.0 as u32 => words[6],
                _ => return None,
            };
            if count == 0 || bytes != u64::from(count) * 4 || bytes > extent || (unordered && bytes != extent) {
                return None;
            }
            Some((copy, address, bytes, count))
        }) else { return None };
    let clock = super::hit::clock()?;
    let upload = crate::hwrt::capture_blas_versions(list)?;
    if upload.1 != BLAS_BYTES {
        return None;
    }
    let (owner, owner_state) = crate::external::host_texture(list, owner as crate::object::This, D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32)?;
    let owner_state = D3D12_RESOURCE_STATES(owner_state as i32);
    let [jx, jy] = [0, 1].map(|axis| (view.jitter[axis] * SIZE[axis] as f32 * [-0.5, 0.5][axis]).to_bits());
    let [px, py, pz] = view.position.map(f32::to_bits);
    let [fx, fy, fz] = [0, 1, 2].map(|axis| (-view.view_to_world[2][axis]).to_bits());
    // SAFETY: the signed view metadata and each source range match the fixed snapshot layout.
    unsafe {
        crate::barstat::rb(cmd, &[
            transition(mailbox, COMMON, COPY_DEST),
            transition(clock, COMMON, COPY_SOURCE),
            transition(&owner, owner_state, COPY_SOURCE),
            transition(arguments, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, COPY_SOURCE),
        ]);
        cmd.CopyBufferRegion(mailbox, PRODUCER + 4, clock, 0, 4);
        cmd.CopyBufferRegion(mailbox, ARGUMENTS, arguments, at, 12);
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&owner),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(mailbox),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: OWNERS, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R32_UINT, Width: SIZE[0], Height: SIZE[1], Depth: 1, RowPitch: OWNER_PITCH,
                },
            } },
        };
        cmd.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        for ((copy, address, bytes, _), offset) in [(&words, WORDS), (&groups, GROUPS), (&pixels, PIXELS)] {
            crate::barstat::rb(cmd, &[uav_barrier(&copy.buffer), transition(&copy.buffer, COMMON, COPY_SOURCE)]);
            cmd.CopyBufferRegion(mailbox, offset, &copy.buffer, copy.offset(*address), *bytes);
            crate::barstat::rb(cmd, &[transition(&copy.buffer, COPY_SOURCE, COMMON)]);
            list.keep(&copy.buffer);
        }
        cmd.CopyBufferRegion(mailbox, BLAS, &upload.0, 0, BLAS_BYTES);
        write(&list2, mailbox, PRODUCER + 8, &[depth.serial as u32, (depth.serial >> 32) as u32, jx, jy,
            SIZE[0], SIZE[1], groups.3, pixels.3, px, py, pz, fx, fy, fz, SUBMITTED_TLAS, 0]);
        let unordered = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        crate::barstat::rb(cmd, &[
            transition(mailbox, COPY_DEST, unordered),
            transition(clock, COPY_SOURCE, COMMON),
            transition(&owner, COPY_SOURCE, owner_state),
            transition(arguments, COPY_SOURCE, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT),
        ]);
        let layout = [TLAS0 as u32, TLAS1 as u32, MAX_INSTANCES, TLAS_BYTES as u32];
        cmd.SetPipelineState(&copy_pass.pipeline);
        cmd.SetComputeRootSignature(&copy_pass.root);
        cmd.SetComputeRoot32BitConstants(0, layout.len() as u32, layout.as_ptr().cast(), 0);
        cmd.SetComputeRootDescriptorTable(1, handles[0]);
        cmd.SetComputeRootDescriptorTable(2, handles[1]);
        cmd.SetComputeRootUnorderedAccessView(3, mailbox.GetGPUVirtualAddress());
        cmd.Dispatch((MAX_INSTANCES + 1).div_ceil(128), 2, 1);
        crate::barstat::rb(cmd, &[transition(mailbox, unordered, COPY_DEST)]);
        super::hit::write(&list2, mailbox, PRODUCER, &[MAGIC]);
        crate::barstat::rb(cmd, &[transition(mailbox, COPY_DEST, COMMON)]);
    }
    list.keep(clock);
    list.keep(&owner);
    list.keep(arguments);
    list.keep(&upload.0);
    Some(())
}

pub(in crate::streamline) fn take(
    list: &HostList, id: u64, depth_serial: u64, render: [u32; 2], view: &super::View, jitter: [f32; 2], reset: bool,
) -> Option<[ID3D12Resource; 2]> {
    if render != SIZE || !enabled() {
        return None;
    }
    let pool = pool()?;
    let clock = super::hit::clock()?;
    let list2 = list.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
    let index = (id & 1) as usize;
    let current = &pool.history[index];
    let previous = &pool.history[index ^ 1];
    let [px, py, pz] = view.position.map(f32::to_bits);
    let [fx, fy, fz] = [0, 1, 2].map(|axis| (-view.view_to_world[2][axis]).to_bits());
    let cmd = &list.list;
    list.note_rr_native_history();
    // SAFETY: all copies cover the fixed snapshot layout. The direct queue orders its producers and evaluations.
    unsafe {
        crate::barstat::rb(cmd, &[
            transition(&pool.mailbox, COMMON, COPY_SOURCE),
            transition(current, COMMON, COPY_DEST),
            transition(clock, COMMON, COPY_SOURCE),
        ]);
        cmd.CopyBufferRegion(current, 0, &pool.mailbox, 0, TOTAL_BYTES);
        cmd.CopyBufferRegion(current, EVALUATION + 4, clock, 0, 4);
        write(&list2, current, EVALUATION + 8, &[id as u32, (id >> 32) as u32,
            depth_serial as u32, (depth_serial >> 32) as u32, jitter[0].to_bits(), jitter[1].to_bits(),
            SIZE[0], SIZE[1], px, py, pz, fx, fy, fz, u32::from(reset), 0]);
        let stamp = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: current.GetGPUVirtualAddress() + EVALUATION, Value: MAGIC }];
        list2.WriteBufferImmediate(1, stamp.as_ptr(), None);
        crate::barstat::rb(cmd, &[
            transition(&pool.mailbox, COPY_SOURCE, COMMON),
            transition(current, COPY_DEST, COMMON),
            transition(clock, COPY_SOURCE, COMMON),
        ]);
    }
    list.keep(clock);
    list.keep(&pool.mailbox);
    list.keep(current);
    list.keep(previous);
    Some([current.clone(), previous.clone()])
}

pub(in crate::streamline) fn capture(list: &HostList, id: u64, buffers: &[ID3D12Resource; 2]) {
    let Some(host) = crate::host::host() else { return };
    let blocks = [(PRODUCER, 18), (EVALUATION, 18), (ARGUMENTS, 3), (TLAS0, 4), (TLAS1, 4), (BLAS, 4)];
    let words: u32 = blocks.iter().map(|(_, words)| words).sum();
    for (name, buffer) in ["current", "previous"].into_iter().zip(buffers) {
        let Some(readback) = host.read_back_buffer(u64::from(words) * 4) else { continue };
        let mut at = 0;
        // SAFETY: the snapshot and readback contain each copied metadata block.
        unsafe {
            crate::barstat::rb(&list.list, &[transition(buffer, COMMON, COPY_SOURCE)]);
            for (offset, words) in blocks {
                let bytes = u64::from(words) * 4;
                list.list.CopyBufferRegion(&readback, at, buffer, offset, bytes);
                at += bytes;
            }
            crate::barstat::rb(&list.list, &[transition(buffer, COPY_SOURCE, COMMON)]);
        }
        list.keep(buffer);
        list.note_rr_input(crate::capture::RrInputCapture::dwords(format!("native-motion-{id:08}-{name}"), readback, words));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indirect::tests::WarpHarness;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;

    #[test]
    fn copies_submitted_sidecars_and_clears_invalid_headers_on_warp() {
        let Some(mut gpu) = WarpHarness::new() else { return };
        let pass = SidecarCopy::new(&gpu.device).unwrap();
        let bytes = 16 + 64;
        let (first, first_data, _) = gpu.upload_buffer(bytes);
        let (second, second_data, _) = gpu.upload_buffer(bytes);
        let (mailbox, result, address) = gpu.shared_buffer(2 * bytes);
        let first_header = [1u32, 29, 0, 1];
        let second_header = [1u32, 47, 0, 1];
        // SAFETY: mapped buffers and descriptors cover both records. The test waits before changing them.
        unsafe {
            for (data, header, fill) in [(first_data, first_header, 120), (second_data, second_header, 197)] {
                data.cast::<[u32; 4]>().write(header);
                data.add(16).cast::<[u32; 16]>().write([fill; 16]);
            }
            let heap: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            }).unwrap();
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV {
                    NumElements: (bytes / 4) as u32, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default()
                } },
            };
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let cpu = |i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + (i * step) as usize };
            let handle = |i| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(i * step) };
            let layout = [0u32, bytes as u32, 1, bytes as u32];
            let unordered = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            for invalid in [false, true] {
                gpu.device.CreateShaderResourceView(&first, Some(&desc), cpu(0));
                gpu.device.CreateShaderResourceView(&second, Some(&desc), cpu(1));
                gpu.list.ResourceBarrier(&[transition(&mailbox, COMMON, unordered)]);
                gpu.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                gpu.list.SetPipelineState(&pass.pipeline);
                gpu.list.SetComputeRootSignature(&pass.root);
                gpu.list.SetComputeRoot32BitConstants(0, 4, layout.as_ptr().cast(), 0);
                gpu.list.SetComputeRootDescriptorTable(1, handle(0));
                gpu.list.SetComputeRootDescriptorTable(2, handle(1));
                gpu.list.SetComputeRootUnorderedAccessView(3, address);
                gpu.list.Dispatch(1, 2, 1);
                gpu.list.ResourceBarrier(&[transition(&mailbox, unordered, COMMON)]);
                if invalid {
                    first_data.cast::<u32>().write(2);
                    gpu.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), cpu(0));
                } else {
                    gpu.device.CreateShaderResourceView(&second, Some(&desc), cpu(0));
                }
                gpu.device.CreateShaderResourceView(&first, Some(&desc), cpu(1));
                gpu.submit_and_wait();
                let result = result.cast::<u32>();
                let second_slot = result.add((bytes / 4) as usize);
                assert_eq!(result.cast::<[u32; 4]>().read(), if invalid { [0; 4] } else { second_header });
                assert_eq!(second_slot.cast::<[u32; 4]>().read(), if invalid { [0; 4] } else { first_header });
                if !invalid {
                    assert_eq!(result.add(4).cast::<[u32; 16]>().read(), [197; 16]);
                    assert_eq!(second_slot.add(4).cast::<[u32; 16]>().read(), [120; 16]);
                }
            }
        }
    }
}
