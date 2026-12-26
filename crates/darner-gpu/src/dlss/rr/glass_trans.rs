//! Exact per-pixel dual-source forward glass transmittance capture (`mrt1.rgb`) for RTXPT v2.
//!
//! Translated dual-source forward RT glass pixel shaders (`darner_shader::emit::lower::glass_smudge`)
//! write `mrt1.rgb` (spectral Beer-Lambert transmittance: ruby-red taillights, amber blinkers,
//! smoked automotive windows, clear architectural glass) multiplicatively into a persistent
//! render-resolution `R16G16B16A16_FLOAT` UAV (`raw_trans`) kept permanently in
//! `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`, with zero writes to the HDR colour buffer.
//!
//! Right before `rtxpt_v2::execute::run_frame`, [`prepare_for_rtxpt_v2`] runs one lightweight
//! compute pass that snapshots `raw_trans` into `trans_out` (`t36`) and clears `raw_trans` to zero.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use darner_shader::emit::GLASS_SMUDGE_SLOT_MASK;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{color_guides, convert};
use crate::host::HostList;
use crate::object::This;

const TRANS_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

struct State {
    size: [u32; 2],
    /// Persistent UAV written by dual-source forward glass PS draws; stays in `UNORDERED_ACCESS`.
    raw_trans: Option<ID3D12Resource>,
    /// True once `raw_trans` has been zero-cleared on the GPU at least once.
    cleared: bool,
    /// Dynamic UAV descriptor slot in each bound title view `HostHeap` pointing to `raw_trans`.
    slots: Vec<(usize, u32)>,
    /// Snapshot SRV texture read by RTXPT v2 `t_RageGlassTrans` (rests in `convert::STATE`).
    trans_out: Option<ID3D12Resource>,
    logged_slot: bool,
}

// SAFETY: COM pointers and descriptor indices guarded by `STATE` mutex.
unsafe impl Send for State {}

static STATE: Mutex<State> = Mutex::new(State {
    size: [0, 0],
    raw_trans: None,
    cleared: false,
    slots: Vec::new(),
    trans_out: None,
    logged_slot: false,
});

/// Latest presentation frame (`presented() + 1`) on which a dual-source forward glass draw bound
/// `USER_GLASS_TRANS_UAV`, allowing [`prepare_for_rtxpt_v2`] to skip work on glass-free frames.
static LAST_WRITE_FRAME: AtomicU64 = AtomicU64::new(0);
/// Lock-free steady-state cache for `(view_heap, encoded_uav_word)` once `raw_trans` is cleared.
static FAST_HEAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FAST_WORD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Returns the `USER_GLASS_TRANS_UAV` root word for a dual-source forward glass pixel shader draw,
/// or `0` when RTXPT v2 is not armed, not yet cleared, or targeting an off-screen surface.
pub(crate) fn uav_word(targets: &[usize], _depth: usize, view_heap: usize) -> u32 {
    if !crate::rtxpt_v2::is_enabled() || targets.len() != 1 || view_heap == 0 {
        return 0;
    }
    let color_serial = color_guides::color_serial();
    if color_serial == 0 {
        return 0;
    }
    if crate::resource::host_copy_made(targets[0] as This).map_or(0, |h| h.serial) != color_serial {
        return 0;
    }
    if FAST_HEAP.load(std::sync::atomic::Ordering::Acquire) == view_heap {
        let word = FAST_WORD.load(Relaxed);
        if word != 0 {
            LAST_WRITE_FRAME.store(crate::queue::presented() + 1, Relaxed);
            return word;
        }
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !st.cleared {
        return 0;
    }
    let Some(raw_trans) = st.raw_trans.clone() else {
        return 0;
    };
    let slot = if let Some(&(_, slot)) = st.slots.iter().find(|&&(h, _)| h == view_heap) {
        slot
    } else {
        let Some(host) = crate::host::host() else {
            return 0;
        };
        let Some(host_heap) = crate::descriptor::heap(view_heap as This).host() else {
            return 0;
        };
        let Some(slot) = host_heap.dynamic(1) else {
            return 0;
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: TRANS_FORMAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
            },
        };
        // SAFETY: `raw_trans` is a live R16G16B16A16_FLOAT UAV texture and `slot` is an owned
        // dynamic descriptor slot in `host_heap`.
        unsafe {
            host.device.CreateUnorderedAccessView(
                &raw_trans,
                None::<&ID3D12Resource>,
                Some(&desc),
                host_heap.cpu(slot),
            );
        }
        st.slots.push((view_heap, slot));
        if !st.logged_slot {
            st.logged_slot = true;
            tracing::info!(
                slot,
                size = format_args!("{}x{}", st.size[0], st.size[1]),
                "RTXPT v2: bound dual-source forward glass transmittance UAV descriptor slot"
            );
        }
        slot
    };
    LAST_WRITE_FRAME.store(crate::queue::presented() + 1, Relaxed);
    let word = slot & GLASS_SMUDGE_SLOT_MASK;
    FAST_WORD.store(word, Relaxed);
    FAST_HEAP.store(view_heap, std::sync::atomic::Ordering::Release);
    word
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0, numDescriptors=2))"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    // 0 = snapshot raw_trans -> trans_out and clear raw_trans, 1 = clear raw_trans & trans_out only.
    uint pass_mode;
    uint _pad;
};
RWTexture2D<float4> raw_trans : register(u0);
RWTexture2D<float4> trans_out : register(u1);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    if (pass_mode != 0u) {
        raw_trans[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
        trans_out[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    float4 t = raw_trans[id.xy];
    if (t.a > 0.0) {
        raw_trans[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
        if (!all(isfinite(t))) {
            t = float4(0.0, 0.0, 0.0, 0.0);
        } else {
            t = float4(saturate(t.rgb), 1.0);
        }
        trans_out[id.xy] = t;
    } else {
        trans_out[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
    }
}
"#;

struct Pipeline {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: immutable D3D12 pipeline objects.
unsafe impl Send for Pipeline {}
// SAFETY: immutable D3D12 pipeline objects.
unsafe impl Sync for Pipeline {}

fn pipeline(device: &ID3D12Device) -> Result<&'static Pipeline, String> {
    static MADE: OnceLock<Result<Pipeline, String>> = OnceLock::new();
    MADE.get_or_init(|| {
        let code = super::compile_cs(SOURCE, "main")
            .map_err(|e| format!("glass trans prepare shader: {e}"))?;
        let bytes = code.as_slice();
        // SAFETY: compiled DXIL bytecode matches `RS`.
        unsafe {
            let root: ID3D12RootSignature = crate::root_text::make(device, SOURCE, bytes)
                .map_err(|e| format!("glass trans root signature: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("glass trans PSO: {e}"))?;
            Ok(Pipeline { root, pso })
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn create_raw_uav_texture(device: &ID3D12Device, size: [u32; 2]) -> Result<ID3D12Resource, String> {
    let mut texture: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: TRANS_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    // SAFETY: committed Texture2D created directly in `UNORDERED_ACCESS`.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut texture,
            )
            .map_err(|e| format!("glass trans raw UAV texture: {e}"))?;
    }
    texture.ok_or_else(|| "glass trans raw UAV texture missing".into())
}

fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: non-owning copy of live COM pointer for the duration of `ResourceBarrier`.
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

fn transition_barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: non-owning copy of live COM pointer for the duration of `ResourceBarrier`.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Snapshots `raw_trans` into `trans_out` (for RTXPT v2 `t36` SRV binding) and clears `raw_trans`
/// in-place for the next frame.
pub(crate) fn prepare_for_rtxpt_v2(host: &HostList, render: [u32; 2]) -> Option<ID3D12Resource> {
    if !crate::rtxpt_v2::is_armed() || render.contains(&0) {
        return None;
    }
    let device = &crate::host::host()?.device;
    let pipe = match pipeline(device) {
        Ok(p) => p,
        Err(why) => {
            super::once!(warn, "RTXPT v2 glass trans: {why}");
            return None;
        }
    };

    let now = crate::queue::presented() + 1;
    let last_write = LAST_WRITE_FRAME.load(Relaxed);
    let active_frame = last_write != 0 && now.saturating_sub(last_write) <= 1;

    let (raw_trans, trans_out, pass_mode) = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.size != render || st.raw_trans.is_none() {
            let raw = create_raw_uav_texture(device, render).ok()?;
            let out = convert::texture(device, render, TRANS_FORMAT).ok()?;
            st.size = render;
            st.raw_trans = Some(raw);
            st.trans_out = Some(out);
            st.slots.clear();
            st.cleared = false;
            FAST_HEAP.store(0, std::sync::atomic::Ordering::Release);
            FAST_WORD.store(0, Relaxed);
            st.logged_slot = false;
        }
        let mode = if !st.cleared {
            st.cleared = true;
            1u32
        } else if active_frame {
            0u32
        } else {
            2u32
        };
        (
            st.raw_trans.clone().expect("raw_trans allocated"),
            st.trans_out.clone().expect("trans_out allocated"),
            mode,
        )
    };

    if pass_mode == 2u32 {
        return None;
    }

    let slice = super::alloc_descriptors(device, 2).ok()?;
    let srv_state = D3D12_RESOURCE_STATES(convert::STATE as i32);
    // SAFETY: live descriptors, textures, and open host command list.
    unsafe {
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: TRANS_FORMAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
            },
        };
        device.CreateUnorderedAccessView(&raw_trans, None::<&ID3D12Resource>, Some(&uav_desc), slice.at(0));
        device.CreateUnorderedAccessView(&trans_out, None::<&ID3D12Resource>, Some(&uav_desc), slice.at(1));

        let pre = [
            uav_barrier(&raw_trans),
            transition_barrier(&trans_out, srv_state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ];
        host.list.ResourceBarrier(&pre);

        let words: [u32; 4] = [render[0], render[1], pass_mode, 0];
        host.list.SetDescriptorHeaps(&[Some(slice.heap.clone())]);
        host.list.SetComputeRootSignature(&pipe.root);
        host.list.SetPipelineState(&pipe.pso);
        host.list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        host.list.SetComputeRootDescriptorTable(1, slice.gpu_handle());
        host.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);

        let post = [
            uav_barrier(&raw_trans),
            transition_barrier(&trans_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, srv_state),
        ];
        host.list.ResourceBarrier(&post);
    }

    host.keep(&raw_trans);
    host.keep(&trans_out);
    (pass_mode == 0u32).then_some(trans_out)
}

#[cfg(all(test, windows))]
mod tests {
    use super::SOURCE;

    #[test]
    fn compiles_glass_trans_prepare_shader() {
        let bytecode = super::super::compile_cs(SOURCE, "main")
            .expect("glass trans prepare HLSL must compile");
        assert!(!bytecode.is_empty());
        crate::root_text::check::compute(SOURCE, &[&bytecode]);
    }
}
