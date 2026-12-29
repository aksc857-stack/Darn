//! Native GTA VI per-dispatch / per-draw input capture for RTXPT v2.
//!
//! Reads `*scene` (`slot 0`) and pass (`slot 1`) descriptors directly from Native's `Recorder`
//! (`says`, `bytes_said`, `structure_said`, `r.space.read`, `r.textures.get`) — zero deferred
//! Classic submit patches and zero console descriptor translation.

use super::bridge::{self, DecodedView, V2List};
use super::execute::{self, Stage3OpaqueInputs};
use super::frame_inputs::{self, BufferSlice, Stage2MatTables, WaterOptics};
use crate::render::engine::Pipe;
use crate::render::recorder::Recorder;
use crate::render::records::Says;
use crate::render::textures::Tex;
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_UNORDERED_ACCESS_VIEW_DESC, ID3D12GraphicsCommandList7,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8_TYPELESS, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R11G11B10_FLOAT,
    DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16_TYPELESS, DXGI_FORMAT_R16G16_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R32_TYPELESS,
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R32G32B32A32_TYPELESS,
};

/// Resolves a `(slot, entry)` descriptor in `pipe` to a live GPU `BufferSlice` via `Space`.
///
/// # Safety
/// Must be called inside `Recorder::dispatch` / `draw` while the current context's tables are live.
unsafe fn read_buf_slice(rec: &mut Recorder, pipe: Pipe, slot: u8, entry: u32) -> Option<BufferSlice> {
    let r = rec.shared();
    // SAFETY: caller's contract.
    let (title_addr, bytes) = unsafe { rec.bytes_said(pipe, slot, entry)? };
    if title_addr == 0 || bytes == 0 {
        return None;
    }
    let addr = r.space.title_address(title_addr);
    let (res, off) = r.space.place_of_any(addr)?;
    Some(BufferSlice {
        resource: res.clone(),
        offset: off,
        size: bytes,
    })
}

/// Resolves a `(slot, entry)` descriptor in `pipe` to a live Native `Arc<Tex>`.
///
/// # Safety
/// Must be called inside `Recorder::dispatch` / `draw` while the current context's tables are live.
unsafe fn read_tex(rec: &mut Recorder, pipe: Pipe, slot: u8, entry: u32) -> Option<Arc<Tex>> {
    let r = rec.shared();
    // SAFETY: caller's contract.
    match unsafe { rec.says(pipe, slot, entry)? } {
        Says::Shader { resource, .. } | Says::Unordered { resource, .. } => {
            r.textures.get(resource.object)
        }
        _ => None,
    }
}

/// Reads raw CPU bytes from a CBV or buffer descriptor `(slot, entry)` via `r.space.read`.
///
/// GTA VI binds several scene constant tables (`*scene + 0x2C0`, `*scene + 0x300`) as raw/buffer
/// descriptors rather than `Says::Constant`, so fall back to `rec.bytes_said` matching Classic
/// `draw.rs:9920-9940` 1:1.
///
/// # Safety
/// Must be called inside `Recorder::dispatch` / `draw` while the current context's tables are live.
unsafe fn read_cbv_bytes(rec: &mut Recorder, pipe: Pipe, slot: u8, entry: u32, dst: &mut [u8]) -> bool {
    let r = rec.shared();
    // SAFETY: caller's contract.
    let (address, size) = match unsafe { rec.says(pipe, slot, entry) } {
        Some(Says::Constant { address, size }) => (address, u64::from(size)),
        _ => match unsafe { rec.bytes_said(pipe, slot, entry) } {
            Some((a, s)) if a != 0 && s > 0 => (a, s),
            _ => return false,
        },
    };
    if size < dst.len() as u64 {
        return false;
    }
    // SAFETY: caller guarantees the CBV range in `Space` is valid for `dst.len()` bytes.
    unsafe { r.space.read(r.space.title_address(address), dst.as_mut_ptr(), dst.len() as u64) }
}

/// Decodes a `u32` SRV mip/format override from a Native `Says::Shader` descriptor if present.
fn srv_desc_from_says(desc: Option<[u32; 10]>) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    let d = desc?;
    if d[1] != 4 {
        return None;
    }
    let mut out = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(d[0] as i32),
        ViewDimension: windows::Win32::Graphics::Direct3D12::D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: if d[2] != 0 { d[2] } else { 0x1688 },
        ..Default::default()
    };
    out.Anonymous.Texture2D.MostDetailedMip = d[4];
    out.Anonymous.Texture2D.MipLevels = if d[5] == 0 { u32::MAX } else { d[5] };
    Some(out)
}

/// Decodes a `u32` UAV mip/format override from a Native `Says::Unordered` descriptor if present.
fn uav_desc_from_says(desc: Option<[u32; 10]>) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    let d = desc?;
    if d[1] != 4 {
        return None;
    }
    let mut out = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT(d[0] as i32),
        ViewDimension: windows::Win32::Graphics::Direct3D12::D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    out.Anonymous.Texture2D.MipSlice = d[2];
    Some(out)
}

/// Resolves a `(slot, entry)` SRV/UAV texture together with its optional D3D12 view descriptor.
///
/// # Safety
/// Must be called inside `Recorder::dispatch` / `draw`.
unsafe fn read_tex_srv(
    rec: &mut Recorder,
    pipe: Pipe,
    slot: u8,
    entry: u32,
) -> Option<(Arc<Tex>, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>)> {
    let r = rec.shared();
    // SAFETY: caller's contract.
    match unsafe { rec.says(pipe, slot, entry)? } {
        Says::Shader { resource, desc } => Some((r.textures.get(resource.object)?, srv_desc_from_says(desc))),
        _ => None,
    }
}

/// Resolves a `(slot, entry)` UAV texture together with its optional D3D12 view descriptor.
///
/// # Safety
/// Must be called inside `Recorder::dispatch` / `draw`.
unsafe fn read_tex_uav(
    rec: &mut Recorder,
    pipe: Pipe,
    slot: u8,
    entry: u32,
) -> Option<(Arc<Tex>, Option<D3D12_UNORDERED_ACCESS_VIEW_DESC>)> {
    let r = rec.shared();
    // SAFETY: caller's contract.
    match unsafe { rec.says(pipe, slot, entry)? } {
        Says::Unordered { resource, desc } => Some((r.textures.get(resource.object)?, uav_desc_from_says(desc))),
        _ => None,
    }
}

/// Decodes a 480-byte GTA VI camera CBV directly into a `DecodedView` (rejecting non-camera CBVs).
fn decode_cam_view(bytes: &[u8; 480]) -> Option<DecodedView> {
    let word = |i: usize| f32::from_le_bytes([bytes[4 * i], bytes[4 * i + 1], bytes[4 * i + 2], bytes[4 * i + 3]]);
    let block = |at: usize| -> [[f32; 4]; 4] {
        std::array::from_fn(|r| std::array::from_fn(|c| word(at + 4 * r + c)))
    };
    let world_to_view = block(0);
    let mut projection = block(16);
    let view_to_world = block(32);
    let offset = [word(48), word(49), word(50)];
    if !offset.iter().chain(projection.iter().flatten()).all(|v| v.is_finite()) {
        return None;
    }
    if projection[0][0] <= 0.0 || projection[1][1] <= 0.0 || projection[2][3] != -1.0 || projection[3][3] != 0.0 {
        return None;
    }
    let jitter = [projection[2][0], projection[2][1]];
    projection[2][0] = 0.0;
    projection[2][1] = 0.0;
    let scale = [projection[0][0], projection[1][1]];
    // Exact inverse of reverse-Z perspective projection `P` (row-vector convention):
    let mut inv_p = [[0.0f32; 4]; 4];
    inv_p[0][0] = 1.0 / projection[0][0];
    inv_p[1][1] = 1.0 / projection[1][1];
    inv_p[2][3] = if projection[3][2].abs() > 1e-12 { 1.0 / projection[3][2] } else { 0.0 };
    inv_p[3][2] = -1.0;
    inv_p[3][3] = if projection[3][2].abs() > 1e-12 { projection[2][2] / projection[3][2] } else { 0.0 };
    Some(DecodedView {
        view_to_world,
        world_to_view,
        projection,
        inverse_projection: inv_p,
        eye: offset.map(|v| -v),
        jitter,
        scale,
    })
}

/// Action returned by `intercept_dispatch` / `intercept_draw` to `Recorder`.
///
/// Whenever an interceptor calls `rec.aside(...)` (which closes the active command list via
/// `self.end()`), it MUST return either `Skip` or `RebindAndContinue` — NEVER `Continue` — so
/// `Recorder` never submits a `Draw*`/`Dispatch*` onto the closed command list!
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InterceptAction {
    /// Proceed with the original draw/dispatch on the existing open command list.
    Continue,
    /// `rec.aside(...)` closed the previous list; open a fresh list and re-bind state before
    /// executing the original draw/dispatch.
    RebindAndContinue,
    /// Skip/replace the original draw/dispatch completely.
    Skip,
}

/// Fast pre-`arguments()` check for pure-skip redundant RAGE compute passes (eliminates
/// ~100+ redundant descriptor-table builds & barrier emissions per frame!).
#[inline]
pub(crate) fn can_fast_skip_compute(rec: &Recorder) -> bool {
    if !super::is_enabled() || super::skip_rage_rt_mode() == 0 {
        return false;
    }
    let Some(hash) = rec.hashes()[0] else {
        return false;
    };
    let bits = super::decomm_bits_for(hash);
    if (bits & super::DECOMM_COMPUTE_REDUNDANT) == 0 {
        return false;
    }
    if (bits
        & (super::DECOMM_COMPUTE_CAPTURE
            | super::DECOMM_COMPUTE_STAGE2_MAT
            | super::DECOMM_COMPUTE_WATER_SUN_SHADOW))
        != 0
    {
        return false;
    }
    !matches!(
        hash,
        0x7168_dd78_1ca7_efb9
            | 0xfd83_93c7_f4e0_e3da
            | 0x1127_6d0c_8bbe_180a
            | 0x0494_59e0_c78e_0d50
            | 0x441c_0b39_40dd_fa2d
            | 0x1069_ceb5_74bc_92ca
            | 0x0687_86c4_b7e0_4851
            | 0x002e_93a6_cc2a_a355
            | 0x07c9_3bfb_77fe_cebb
            | 0x0e64_f14f_ae06_0d04
            | 0x559d_9f01_84e1_5fe3
            | 0x96cc_b14e_f981_fd85
            | 0x78f5_4f95_839e_3adf
            | 0x93cb_d0fb_e56c_13e3
            | 0x84ca_b312_955c_0693
            | 0xf686_2e90_ad2e_032d
            | 0x06bb_6e72_8c7c_99bf
            | 0xb48d_48f8_304e_5bd3
            | 0x6d7f_e774_5ab9_c6d8
            | 0x3592_426e_3e91_42d8
            | 0xb58e_b3ca_6ee4_6427
            | 0xaeb9_3e08_8825_0bd3
            | 0xa74a_0746_279f_960d
            | 0x1782_9ac7_1aab_4e8d
            | 0xa1b2_0bc4_7e3c_9597
            | 0xafee_a48b_bb99_13ad
            | 0xe8c9_6235_8d86_2e3f
            | 0x8816_46f6_29ed_5b13
            | 0xb1e1_f8b5_8b12_a8bb
            | 0x1250_dc06_56b3_c091
            | 0x2219_25bf_9ed4_e06e
            | 0x7ec1_22fc_9eed_f367
            | 0xd50c_03da_6d93_5d87
            | 0xf656_e96a_62bb_116b
            | 0x693d_1d78_7d4a_22eb
            | 0x22f3_f0f7_4693_bff9
            | 0x9701_445d_b7a7_e2f9
            | 0x9ad3_5778_22ed_8af2
            | 0xa41f_0b55_3a07_e79d
            | 0xffd9_788b_a9fe_c033
            | 0xfb51_5ca9_5d69_4c18
            | 0x43ce_3255_529b_200a
            | 0xe9c3_9e7e_fe3c_508d
            | 0xc2d3_fdef_fa83_9418
            | 0x534b_3645_dd34_4ab2
            | 0x8137_8347_8ebb_80e6
            | 0xa96b_b7e1_9625_fc8d
            | 0xcad2_edef_5ece_a3ba
            | 0x5772_4872_8544_d74b
            | 0xe9f0_44cc_2135_ac16
            | 0x5dc3_b259_8662_2949
            | 0x2561_af95_77c4_7289
            | 0x6871_d6e4_b3ac_9a10
            | 0xa101_79ab_7eda_0dc3
    )
}

/// Fast pre-`bind_targets`/`arguments()` skip for dead deferred & planar mirror draws.
#[inline]
pub(crate) fn can_fast_skip_draw_before_targets(rec: &Recorder) -> bool {
    if !super::is_enabled() || super::skip_rage_rt_mode() == 0 {
        return false;
    }
    let [_, vertex, pixel] = rec.hashes();
    let Some(phash) = pixel else {
        return false;
    };
    let bits = super::decomm_bits_for(phash);
    let vbits = vertex.map_or(0, super::decomm_bits_for);
    let any_bits = bits | vbits;
    (any_bits & super::DECOMM_GRAPHICS_DEAD_PASS) != 0
        || (super::skip_rage_rt_mode() != 2
            && ((any_bits & super::DECOMM_GRAPHICS_MIRROR) != 0
                || matches!(
                    phash,
                    0x12ac_f5ee_639f_2bd7 | 0x61e9_8125_98bd_0254 | 0xb40b_64d9_7932_f31d
                )))
}

/// Fast pre-`fixed_state`/`arguments()` skip for draws #2..#480 of `TL_PS_PBR_MATERIAL_*`
/// once Stage 3 has already run for this frame's `(color_tex.id, cam_bytes)`!
///
/// # Safety
/// Must be called after `bind_targets` inside `Recorder::draw`.
pub(crate) unsafe fn can_fast_skip_stage3_draw(rec: &mut Recorder) -> bool {
    if !super::is_enabled()
        || super::skip_rage_rt_mode() == 0
        || !super::arch2a_enabled()
        || super::freeze::is_frozen()
    {
        return false;
    }
    let Some(phash) = rec.hashes()[2] else {
        return false;
    };
    if (super::decomm_bits_for(phash) & super::DECOMM_GRAPHICS_STAGE3_OPAQUE) == 0 {
        return false;
    }
    let Some(color_tex) = rec.bound_colour() else {
        return false;
    };
    let mut cam_bytes = [0u8; 480];
    // SAFETY: caller's contract.
    if !unsafe { read_cbv_bytes(rec, Pipe::Graphics, 1, 12, &mut cam_bytes) } {
        return false;
    }
    let fast_sig = execute::compute_stage3_frame_sig(color_tex.id as usize, 0, &cam_bytes);
    execute::stage3_fast_already_claimed(fast_sig)
}

/// Full compute dispatch interceptor called from `Recorder::dispatch` right after `self.arguments(...)`.
///
/// # Safety
/// Must be called from `Recorder::dispatch` with `self.arguments(...)` already completed.
pub(crate) unsafe fn intercept_dispatch(
    rec: &mut Recorder,
    list: &ID3D12GraphicsCommandList7,
    pipe: Pipe,
) -> InterceptAction {
    // SAFETY: caller's contract.
    unsafe { on_dispatch(rec, list, pipe) };
    if !super::is_enabled() {
        return InterceptAction::Continue;
    }
    let Some(hash) = rec.hashes()[0] else {
        return InterceptAction::Continue;
    };
    let r = rec.shared();
    let mut ran_aside = false;

    // 1. Arch 2A underwater seabed pre-filter right before `cad2edef5ecea3ba` turbidity blur
    //    (cures golden-tan seabed fireflies on shallow coastal/canal water; dispatch still runs!).
    if super::arch2a_enabled() && execute::is_engine_ready() && hash == 0xcad2_edef_5ece_a3ba {
        // SAFETY: caller's contract (`roots[1]` entry 4 = `+0x80` = `primary_color` `t424`).
        if let Some((pc_tex, pc_srv)) = unsafe { read_tex_srv(rec, pipe, 1, 4) } {
            let mut used = vec![pc_tex.clone()];
            let render_sz = [pc_tex.title.width as u32, pc_tex.title.height];
            if let Some(od) = bridge::rr_compat::gbuffer::latest_depth_tex_for(render_sz, 4)
                && !used.iter().any(|u| u.id == od.id)
            {
                used.push(od);
            }
            if let Some((ws, wd)) = bridge::rr_compat::water::latest_surface_texs(6) {
                for t in [ws, wd] {
                    if !used.iter().any(|u| u.id == t.id) {
                        used.push(t);
                    }
                }
            }
            // SAFETY: caller's contract; `aside` leaves all `used` textures in `Layout::Home` (`COMMON`).
            unsafe {
                rec.aside(&used, |aside_list| {
                    let v2 = V2List::new(aside_list, &r.device, &r.views);
                    if let Some((curr_hist, opaque_depth, water_depth)) =
                        execute::record_water_seabed_denoise_pass1(&v2, (&pc_tex.resource, pc_srv))
                    {
                        bridge::transition(&v2, &pc_tex.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        let _ = execute::record_water_seabed_apply(
                            &v2,
                            &pc_tex.resource,
                            &curr_hist,
                            &opaque_depth,
                            &water_depth,
                        );
                        bridge::transition(&v2, &pc_tex.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                    }
                });
            }
            ran_aside = true;
        }
    }

    // 1b. Arch 2A frosted-glass prefilter replacement (`2da4beb386509b77` / `3d002bca51069e01` / `f753697c1c03772b`).
    if super::arch2a_enabled()
        && execute::is_engine_ready()
        && matches!(hash, 0x2da4_beb3_8650_9b77 | 0x3d00_2bca_5106_9e01 | 0xf753_697c_1c03_772b)
    {
        if hash == 0x2da4_beb3_8650_9b77 {
            // SAFETY: caller's contract.
            let (gd, pc, od, mips) = unsafe {
                (
                    read_tex_srv(rec, pipe, 1, 0),
                    read_tex_srv(rec, pipe, 1, 1),
                    read_tex_srv(rec, pipe, 1, 2),
                    [
                        read_tex_uav(rec, pipe, 1, 5), // +0xa0 = Mip0
                        read_tex_uav(rec, pipe, 1, 6), // +0xc0 = Mip1
                        read_tex_uav(rec, pipe, 1, 4), // +0x80 = Mip2
                        read_tex_uav(rec, pipe, 1, 8), // +0x100 = Mip3
                        read_tex_uav(rec, pipe, 1, 3), // +0x60 = Mip4
                        read_tex_uav(rec, pipe, 1, 7), // +0xe0 = Mip5
                    ],
                )
            };
            if let (Some(gd), Some(pc), Some(od)) = (gd, pc, od) {
                let mut used = vec![gd.0.clone(), pc.0.clone(), od.0.clone()];
                for m in mips.iter().flatten() {
                    if !used.iter().any(|u| u.id == m.0.id) {
                        used.push(m.0.clone());
                    }
                }
                let mut ran = false;
                // SAFETY: caller's contract; `aside` leaves all `used` textures in `Layout::Home`.
                unsafe {
                    rec.aside(&used, |aside_list| {
                        let v2 = V2List::new(aside_list, &r.device, &r.views);
                        let mut transitioned_ids: Vec<u32> = Vec::with_capacity(6);
                        for m in mips.iter().flatten() {
                            if !transitioned_ids.contains(&m.0.id) {
                                transitioned_ids.push(m.0.id);
                                bridge::transition(&v2, &m.0.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                            }
                        }
                        let mip_refs: [Option<(&windows::Win32::Graphics::Direct3D12::ID3D12Resource, Option<D3D12_UNORDERED_ACCESS_VIEW_DESC>)>; 6] =
                            std::array::from_fn(|i| mips[i].as_ref().map(|(t, d)| (&t.resource, *d)));
                        ran = execute::record_glass_trans_prefilter_mip(
                            &v2,
                            (&pc.0.resource, pc.1),
                            (&od.0.resource, od.1),
                            (&gd.0.resource, gd.1),
                            &mip_refs,
                        );
                        transitioned_ids.clear();
                        for m in mips.iter().flatten() {
                            if !transitioned_ids.contains(&m.0.id) {
                                transitioned_ids.push(m.0.id);
                                bridge::transition(&v2, &m.0.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                            }
                        }
                    });
                }
                ran_aside = true;
                if ran {
                    return InterceptAction::Skip;
                }
            }
        } else {
            let vertical = hash == 0xf753_697c_1c03_772b;
            // SAFETY: caller's contract.
            let (src, dst) = unsafe { (read_tex_srv(rec, pipe, 1, 1), read_tex_uav(rec, pipe, 1, 2)) };
            if let (Some(src), Some(dst)) = (src, dst) {
                let mut used = vec![src.0.clone()];
                if dst.0.id != src.0.id {
                    used.push(dst.0.clone());
                }
                let mut ran = false;
                // SAFETY: caller's contract.
                unsafe {
                    rec.aside(&used, |aside_list| {
                        let v2 = V2List::new(aside_list, &r.device, &r.views);
                        bridge::transition(&v2, &dst.0.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        ran = execute::record_glass_trans_blur(
                            &v2,
                            (&src.0.resource, src.1),
                            (&dst.0.resource, dst.1),
                            vertical,
                        );
                        bridge::transition(&v2, &dst.0.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                    });
                }
                ran_aside = true;
                if ran {
                    return InterceptAction::Skip;
                }
            }
        }
    }

    // 2. Redundant RAGE compute passes (`DECOMM_COMPUTE_REDUNDANT`): replace Water & Glass reflections,
    // keep camera/water/glass metadata capture alive, and skip redundant console RTGI/shadow passes!
    let bits = super::decomm_bits_for(hash);
    if (bits & super::DECOMM_COMPUTE_REDUNDANT) != 0 && super::skip_rage_rt_mode() != 0 {
        // BUG-22: Capture live retail `CS_FinalGather_*_1_*_*` `t_RageBentCones` diffuse micro-occlusion
        // CBV (`roots[1]+0x240` = entry 18) before skipping the pass.
        if matches!(
            hash,
            0x50d8_d611_c254_e5ed
                | 0xd0e2_a82c_01b3_fdf1
                | 0x2dc3_64df_5d32_78b8
                | 0xd19c_3feb_e49c_9d35
                | 0x1990_de5f_0da4_0d2e
                | 0xc940_b98b_5601_d7a8
                | 0x940c_2635_dc13_12f4
                | 0x20b2_9129_b7ef_19a1
        ) {
            let mut fg_buf = [0u8; 0x200];
            // SAFETY: caller's contract (`roots[1]` entry 18 = `+0x240` pass CBV).
            let ok = unsafe { read_cbv_bytes(rec, pipe, 1, 18, &mut fg_buf) };
            static ONCE_FG_PROBE: std::sync::Once = std::sync::Once::new();
            if ok {
                let opaque_str = f32::from_le_bytes(fg_buf[0xDC..0xE0].try_into().unwrap());
                let exp_near = f32::from_le_bytes(fg_buf[0xE0..0xE4].try_into().unwrap());
                let exp_far = f32::from_le_bytes(fg_buf[0xE4..0xE8].try_into().unwrap());
                let trans_str = f32::from_le_bytes(fg_buf[0xF8..0xFC].try_into().unwrap());
                let exp_far_alt = f32::from_le_bytes(fg_buf[0x1FC..0x200].try_into().unwrap());
                ONCE_FG_PROBE.call_once(|| {
                    tracing::info!(
                        hash = format_args!("{hash:016x}"),
                        opaque_str,
                        trans_str,
                        exp_near,
                        exp_far,
                        exp_far_alt,
                        "RTXPT v2 CS_FinalGather CBV raw read (roots[1]+0x240)"
                    );
                });
                frame_inputs::note_bent_cone_diff_params(opaque_str, trans_str, exp_near, exp_far, exp_far_alt);
            } else {
                ONCE_FG_PROBE.call_once(|| {
                    // SAFETY: diagnostic check of slot 1 entry 18 descriptor size.
                    let sz = unsafe { rec.bytes_said(pipe, 1, 18) };
                    tracing::warn!(
                        hash = format_args!("{hash:016x}"),
                        bytes_said = ?sz,
                        "RTXPT v2 CS_FinalGather CBV read failed at roots[1] entry 18"
                    );
                });
            }
        }
        // Keep Native `rr.rs` camera / water / glass notes alive even when skipping the pass.
        if matches!(
            hash,
            0x7168_dd78_1ca7_efb9
                | 0xfd83_93c7_f4e0_e3da
                | 0x1127_6d0c_8bbe_180a
                | 0x0494_59e0_c78e_0d50
                | 0x441c_0b39_40dd_fa2d
                | 0x1069_ceb5_74bc_92ca
                | 0x0687_86c4_b7e0_4851
        ) {
            // SAFETY: caller's contract.
            unsafe { rec.tell_of_rays(pipe) };
        }
        let clear_companion_uav = |v2: &V2List<'_>, res: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, fmt: DXGI_FORMAT| {
            match fmt {
                DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R32_UINT, true);
                }
                DXGI_FORMAT_R11G11B10_FLOAT => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R11G11B10_FLOAT, false);
                }
                DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R16G16B16A16_FLOAT, false);
                }
                DXGI_FORMAT_R32G32B32A32_FLOAT | DXGI_FORMAT_R32G32B32A32_TYPELESS => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R32G32B32A32_FLOAT, false);
                }
                DXGI_FORMAT_R8G8_UNORM | DXGI_FORMAT_R8G8_TYPELESS => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R8G8_UNORM, false);
                }
                DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R16G16_FLOAT, false);
                }
                DXGI_FORMAT_R16G16_UNORM => {
                    bridge::clear_tex2d_uav_zero(v2, res, DXGI_FORMAT_R16G16_UNORM, false);
                }
                _ => {}
            }
        };
        if hash == 0x441c_0b39_40dd_fa2d {
            // Water reflection resolve (`roots[1]` entries 10 & 11 = `80*4 / 32`, `88*4 / 32`).
            // Include read-dependency textures (`water_tex`, `water_depth`, `scene_depth`) in `used`
            // so Native's layout tracker guarantees `Layout::Home` (`COMMON`) before SRV reads!
            // SAFETY: caller's contract.
            let targets: Vec<Arc<Tex>> = [10u32, 11u32]
                .into_iter()
                .filter_map(|e| unsafe { read_tex_uav(rec, pipe, 1, e) }.map(|(t, _)| t))
                .collect();
            if !targets.is_empty() {
                let mut used = targets.clone();
                let render_sz = [targets[0].title.width as u32, targets[0].title.height];
                if let Some((ws, wd)) = bridge::rr_compat::water::latest_surface_texs(6) {
                    for t in [ws, wd] {
                        if !used.iter().any(|u| u.id == t.id) {
                            used.push(t);
                        }
                    }
                }
                if let Some(sd) = bridge::rr_compat::gbuffer::latest_depth_tex_for(render_sz, 4)
                    && !used.iter().any(|u| u.id == sd.id)
                {
                    used.push(sd);
                }
                // SAFETY: caller's contract; `aside_named` enables submit-order TLAS/routing/attributes patching.
                unsafe {
                    rec.aside_named(&used, |aside_list, aside_name| {
                        let v2 = V2List::new_named(aside_list, aside_name, &r.device, &r.views);
                        let mut last_id = u32::MAX;
                        for t in &targets {
                            if t.id == last_id {
                                continue;
                            }
                            last_id = t.id;
                            let desc = t.resource.GetDesc();
                            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
                                continue;
                            }
                            bridge::transition(&v2, &t.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                            if matches!(desc.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS) {
                                if execute::record_water_reflections(&v2, &t.resource) {
                                    static ONCE_WREFL: std::sync::Once = std::sync::Once::new();
                                    ONCE_WREFL.call_once(|| {
                                        tracing::info!(
                                            width = desc.Width,
                                            height = desc.Height,
                                            "RTXPT v2 (Native): replaced 441c0b3940ddfa2d with V2WaterReflCS"
                                        );
                                    });
                                } else {
                                    clear_companion_uav(&v2, &t.resource, desc.Format);
                                }
                            } else {
                                clear_companion_uav(&v2, &t.resource, desc.Format);
                            }
                            bridge::transition(&v2, &t.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                        }
                    });
                }
            }
        } else if matches!(
            hash,
            0x1069_ceb5_74bc_92ca | 0x0687_86c4_b7e0_4851 | 0x3499_2f2b_65a7_89a5
        ) && super::arch2a_enabled() {
            // Forward glass reflection resolve (`roots[1]` entries 10 & 11 on `1069ceb5`/`068786c4`,
            // or entries 17 & 19 on `34992f2b65a789a5` `CS_TemporalResolve1_Alpha`).
            let uav_slots: [u32; 2] = if hash == 0x3499_2f2b_65a7_89a5 {
                [17u32, 19u32]
            } else {
                [10u32, 11u32]
            };
            // Include read-dependency textures (`glass_layer`, `water_tex`, `water_depth`, `scene_depth`)
            // in `used` so Native's layout tracker guarantees `Layout::Home` before SRV reads!
            // SAFETY: caller's contract.
            let targets: Vec<Arc<Tex>> = uav_slots
                .into_iter()
                .filter_map(|e| unsafe { read_tex_uav(rec, pipe, 1, e) }.map(|(t, _)| t))
                .collect();
            if !targets.is_empty() {
                let mut used = targets.clone();
                let render_sz = [targets[0].title.width as u32, targets[0].title.height];
                if let Some(gl) = bridge::rr_compat::glass::latest_layer_tex(6, render_sz)
                    && !used.iter().any(|u| u.id == gl.id)
                {
                    used.push(gl);
                }
                if let Some((ws, wd)) = bridge::rr_compat::water::latest_surface_texs(6) {
                    for t in [ws, wd] {
                        if !used.iter().any(|u| u.id == t.id) {
                            used.push(t);
                        }
                    }
                }
                if let Some(sd) = bridge::rr_compat::gbuffer::latest_depth_tex_for(render_sz, 4)
                    && !used.iter().any(|u| u.id == sd.id)
                {
                    used.push(sd);
                }
                // SAFETY: caller's contract; `aside_named` enables submit-order TLAS/routing/attributes patching.
                unsafe {
                    rec.aside_named(&used, |aside_list, aside_name| {
                        let v2 = V2List::new_named(aside_list, aside_name, &r.device, &r.views);
                        let mut last_id = u32::MAX;
                        for t in &targets {
                            if t.id == last_id {
                                continue;
                            }
                            last_id = t.id;
                            let desc = t.resource.GetDesc();
                            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
                                continue;
                            }
                            bridge::transition(&v2, &t.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                            if matches!(desc.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS) {
                                if execute::record_glass_reflections(&v2, &t.resource) {
                                    static ONCE_GREFL: std::sync::Once = std::sync::Once::new();
                                    ONCE_GREFL.call_once(|| {
                                        tracing::info!(
                                            hash = format_args!("{hash:016x}"),
                                            width = desc.Width,
                                            height = desc.Height,
                                            "RTXPT v2 (Native): replaced alpha reflection resolve with V2GlassReflCS"
                                        );
                                    });
                                } else {
                                    clear_companion_uav(&v2, &t.resource, desc.Format);
                                }
                            } else {
                                clear_companion_uav(&v2, &t.resource, desc.Format);
                            }
                            bridge::transition(&v2, &t.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                        }
                    });
                }
            }
        } else if (bits & super::DECOMM_COMPUTE_WATER_SUN_SHADOW) != 0 {
            // Zero-clear skipped `CS_DownsampleAlphaShadowMap` output UAV (`roots[1]` entry 0)
            // so uninitialized/stale water direct-sun specular shadows never leak into `t81`.
            // SAFETY: caller's contract.
            if let Some((uav_tex, _)) = unsafe { read_tex_uav(rec, pipe, 1, 0) } {
                let used = [uav_tex.clone()];
                // SAFETY: caller's contract.
                unsafe {
                    rec.aside(&used, |aside_list| {
                        let v2 = V2List::new(aside_list, &r.device, &r.views);
                        let desc = uav_tex.resource.GetDesc();
                        if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D {
                            bridge::transition(&v2, &uav_tex.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                            clear_companion_uav(&v2, &uav_tex.resource, desc.Format);
                            bridge::transition(&v2, &uav_tex.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                        }
                    });
                }
            }
        }
        return InterceptAction::Skip;
    }

    if ran_aside {
        InterceptAction::RebindAndContinue
    } else {
        InterceptAction::Continue
    }
}

/// Full graphics draw interceptor called from `Recorder::draw` right after `self.arguments(...)`.
///
/// # Safety
/// Must be called from `Recorder::draw` with targets and arguments already bound.
pub(crate) unsafe fn intercept_draw(rec: &mut Recorder) -> InterceptAction {
    let [_, vertex, pixel] = rec.hashes();
    // Always track GTA VI's velocity target (`MOVED`) when armed so Stage 3 gets live motion vectors!
    if vertex == Some(0x4adc_feaa_24ae_6450) && pixel == Some(0x9ab9_6b7a_002d_6ac8) {
        if let Some(vel) = rec.bound_colour() {
            let id = bridge::register_tex(&vel) as usize;
            let frame = bridge::presented_frame() + 1;
            execute::note_velocity_target(id, frame);
        }
        return InterceptAction::Continue;
    }

    if !super::is_enabled() || super::skip_rage_rt_mode() == 0 {
        return InterceptAction::Continue;
    }
    let Some(phash) = pixel else {
        return InterceptAction::Continue;
    };
    let bits = super::decomm_bits_for(phash);
    let vbits = vertex.map_or(0, super::decomm_bits_for);
    let any_bits = bits | vbits;

    // 1. Skip dead deferred / redundant planar mirror draws across BOTH vertex & pixel stages
    //    (matching Classic `draw.rs:3007` and also skipping Native `estimate.rs` mirror shaders).
    if (any_bits & super::DECOMM_GRAPHICS_DEAD_PASS) != 0
        || (super::skip_rage_rt_mode() != 2
            && ((any_bits & super::DECOMM_GRAPHICS_MIRROR) != 0
                || matches!(
                    phash,
                    0x12ac_f5ee_639f_2bd7 | 0x61e9_8125_98bd_0254 | 0xb40b_64d9_7932_f31d
                )))
    {
        return InterceptAction::Skip;
    }

    // 2. Arch 2A water deferred resolve (`PS_ResolveDeferred_0..3`): run ray-traced Near+Far TLAS
    //    water sun shadow into `t81` (`roots[1]` entry 11 = `+0x160`) once per frame right before draw!
    let mut ran_aside = false;
    if super::arch2a_enabled()
        && execute::is_engine_ready()
        && (bits & super::DECOMM_GRAPHICS_WATER_RESOLVE) != 0
    {
        static LAST_WATER_T81_FRAME: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(u64::MAX);
        let cur_frame = bridge::presented_frame();
        if LAST_WATER_T81_FRAME.swap(cur_frame, std::sync::atomic::Ordering::Relaxed) != cur_frame {
            // SAFETY: caller's contract.
            if let Some(t81_tex) = unsafe { read_tex(rec, Pipe::Graphics, 1, 11) } {
                // SAFETY: live D3D12 resource.
                let t81_desc = unsafe { t81_tex.resource.GetDesc() };
                if t81_desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    && (t81_desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                        != windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_NONE
                {
                    let r = rec.shared();
                    let mut used = vec![t81_tex.clone()];
                    if let Some((ws, wd)) = bridge::rr_compat::water::latest_surface_texs(6) {
                        for t in [ws, wd] {
                            if !used.iter().any(|u| u.id == t.id) {
                                used.push(t);
                            }
                        }
                    }
                    // SAFETY: caller's contract; `aside` restores `Layout::Home` (`COMMON`).
                    unsafe {
                        rec.aside(&used, |aside_list| {
                            let v2 = V2List::new(aside_list, &r.device, &r.views);
                            bridge::transition(&v2, &t81_tex.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                            if execute::record_water_sun_shadow(&v2, &t81_tex.resource, &t81_desc) {
                                static ONCE_WSUN: std::sync::Once = std::sync::Once::new();
                                ONCE_WSUN.call_once(|| {
                                    tracing::info!(
                                        width = t81_desc.Width,
                                        height = t81_desc.Height,
                                        "RTXPT v2 (Native): replaced PS_ResolveDeferred t81 with V2WaterSunShadowCS"
                                    );
                                });
                            } else {
                                let clear_fmt = match t81_desc.Format {
                                    DXGI_FORMAT_R8G8_UNORM | DXGI_FORMAT_R8G8_TYPELESS => Some(DXGI_FORMAT_R8G8_UNORM),
                                    DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS => Some(DXGI_FORMAT_R16G16_FLOAT),
                                    DXGI_FORMAT_R16G16_UNORM => Some(DXGI_FORMAT_R16G16_UNORM),
                                    _ => None,
                                };
                                if let Some(fmt) = clear_fmt {
                                    bridge::clear_tex2d_uav_zero(&v2, &t81_tex.resource, fmt, false);
                                }
                            }
                            bridge::transition(&v2, &t81_tex.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                        });
                    }
                    ran_aside = true;
                }
            }
        }
    }

    // 3. Arch 2A Stage-3 opaque path tracing (`TL_PS_PBR_MATERIAL_*`).
    if super::arch2a_enabled()
        && !super::freeze::is_frozen()
        && (bits & super::DECOMM_GRAPHICS_STAGE3_OPAQUE) != 0
    {
        // SAFETY: caller's contract.
        return match unsafe { handle_stage3_opaque(rec) } {
            InterceptAction::Continue if ran_aside => InterceptAction::RebindAndContinue,
            other => other,
        };
    }

    if ran_aside {
        InterceptAction::RebindAndContinue
    } else {
        InterceptAction::Continue
    }
}

/// Intercepts the first `TL_PS_PBR_MATERIAL_*` deferred opaque draw of the frame under Arch 2A,
/// runs `execute::run_stage3_opaque` directly into `primary_color` via `rec.aside(...)`, and
/// returns `InterceptAction::Skip` to skip all ~480 redundant Stage-3 opaque draws!
///
/// # Safety
/// Must be called from `Recorder::draw` with targets & tables populated.
unsafe fn handle_stage3_opaque(rec: &mut Recorder) -> InterceptAction {
    let Some(color_tex) = rec.bound_colour() else {
        return InterceptAction::Continue;
    };
    // SAFETY: live D3D12 resource.
    let cdesc = unsafe { color_tex.resource.GetDesc() };
    if cdesc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || cdesc.Width < 640
        || cdesc.Height < 360
        || (cdesc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) == windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_NONE
    {
        return InterceptAction::Continue;
    }
    let render = [cdesc.Width as u32, cdesc.Height];

    // Camera CBV lives at `slot 1`, entry 12 (`96*4 / 32`, 480 bytes).
    let mut cam_bytes = [0u8; 480];
    // SAFETY: caller's contract.
    if !unsafe { read_cbv_bytes(rec, Pipe::Graphics, 1, 12, &mut cam_bytes) } {
        return InterceptAction::Continue;
    }
    let Some(cam_view) = decode_cam_view(&cam_bytes) else {
        return InterceptAction::Continue;
    };
    // Reject planar mirror views (`det3 < 0` or flipped `projection[0][0] < 0`).
    let m = &cam_view.world_to_view;
    let det3 = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det3 < 0.0 || cam_view.projection[0][0] < 0.0 {
        return InterceptAction::Continue;
    }

    let fast_sig = execute::compute_stage3_frame_sig(color_tex.id as usize, 0, &cam_bytes);
    if execute::stage3_fast_already_claimed(fast_sig) {
        return InterceptAction::Skip;
    }

    // Read live G-buffer textures & `*scene` material/shadow buffers.
    let r = rec.shared();
    // SAFETY: caller's contract.
    let (g0, g1, g2, e3, e4, w5, st, im, bent_cones, scene_depth, shadow_tbl, sss_prof, s3_light_recs, s3_light_cols, hair_luts) = unsafe {
        // Capture mat tuning (+0x2C0 = entry 22: glintScale +0x120, retro +0x124..+0x130, cloth +0x13C/+0x140,
        // iridFade +0x144, diffraction +0x150/+0x154, BentCones specOccStrength +0x228),
        // POM/glint/diffraction tuning (+0x300 = entry 24, +0x134..+0x694),
        // and Deliot-Heitz metallic flake glint profiles (+0x16A0 = entry 181, 768 B).
        let mut bc_buf = [0u8; 0x22C];
        if read_cbv_bytes(rec, Pipe::Graphics, 0, 22, &mut bc_buf) {
            let glint_scale = f32::from_le_bytes(bc_buf[0x120..0x124].try_into().unwrap());
            let rr = f32::from_le_bytes(bc_buf[0x124..0x128].try_into().unwrap());
            let prism_r = f32::from_le_bytes(bc_buf[0x128..0x12C].try_into().unwrap());
            let ri = f32::from_le_bytes(bc_buf[0x12C..0x130].try_into().unwrap());
            let prism_i = f32::from_le_bytes(bc_buf[0x130..0x134].try_into().unwrap());
            let cloth_rough = f32::from_le_bytes(bc_buf[0x13C..0x140].try_into().unwrap());
            let cloth_desat = f32::from_le_bytes(bc_buf[0x140..0x144].try_into().unwrap());
            let ir = f32::from_le_bytes(bc_buf[0x144..0x148].try_into().unwrap());
            let diff_cone = f32::from_le_bytes(bc_buf[0x150..0x154].try_into().unwrap());
            let diff_fres = f32::from_le_bytes(bc_buf[0x154..0x158].try_into().unwrap());
            let wet_off_f16 = u16::from_le_bytes(bc_buf[0x1FA..0x1FC].try_into().unwrap());
            let bc_str = f32::from_le_bytes(bc_buf[0x228..0x22C].try_into().unwrap());
            frame_inputs::note_mat_tuning_cbv(rr, ri, ir);
            frame_inputs::note_cloth_tuning_cbv(cloth_rough, cloth_desat);
            frame_inputs::note_glint_and_prism_2c0(glint_scale, prism_r, prism_i, diff_cone, diff_fres);
            frame_inputs::note_skin_wet_thresh_2c0(super::rage_decode::f16_to_f32(wet_off_f16));
            frame_inputs::note_bent_cone_spec_strength(bc_str);
        }
        // BUG-62 (exact retail `2c062bc4` `TL_PS_PBR_MATERIAL_SKIN_WETNESS`):
        // Capture live `*scene + 0x15C0` (entry 174): `+0x1C` minWetRough, `+0x20` wetRoughScale, `+0x34` wetIntensity.
        let mut sw_buf = [0u8; 0x38];
        if read_cbv_bytes(rec, Pipe::Graphics, 0, 174, &mut sw_buf) {
            let min_wet_rough = f32::from_le_bytes(sw_buf[0x1C..0x20].try_into().unwrap());
            let wet_rough_scale = f32::from_le_bytes(sw_buf[0x20..0x24].try_into().unwrap());
            let wet_intensity = f32::from_le_bytes(sw_buf[0x34..0x38].try_into().unwrap());
            frame_inputs::note_skin_wet_15c0(min_wet_rough, wet_rough_scale, wet_intensity);
        }
        let mut cb300_buf = [0u8; 0x694];
        if read_cbv_bytes(rec, Pipe::Graphics, 0, 24, &mut cb300_buf) {
            let pom = f32::from_le_bytes(cb300_buf[0x134..0x138].try_into().unwrap());
            frame_inputs::note_pom_depth_scale(pom);
            let retro_tilt = f32::from_le_bytes(cb300_buf[0x630..0x634].try_into().unwrap());
            let wet_t0 = f32::from_le_bytes(cb300_buf[0x650..0x654].try_into().unwrap());
            let wet_t1 = f32::from_le_bytes(cb300_buf[0x654..0x658].try_into().unwrap());
            let min_fade = f32::from_le_bytes(cb300_buf[0x658..0x65C].try_into().unwrap());
            let near_start = f32::from_le_bytes(cb300_buf[0x668..0x66C].try_into().unwrap());
            let near_width = f32::from_le_bytes(cb300_buf[0x66C..0x670].try_into().unwrap());
            let far_end = f32::from_le_bytes(cb300_buf[0x670..0x674].try_into().unwrap());
            let far_width = f32::from_le_bytes(cb300_buf[0x674..0x678].try_into().unwrap());
            let diff_gap = f32::from_le_bytes(cb300_buf[0x684..0x688].try_into().unwrap());
            let diff_slit = f32::from_le_bytes(cb300_buf[0x688..0x68C].try_into().unwrap());
            let diff_n = u32::from_le_bytes(cb300_buf[0x690..0x694].try_into().unwrap());
            frame_inputs::note_glint_and_prism_300(
                retro_tilt, wet_t0, wet_t1, min_fade, near_start, near_width, far_end, far_width,
                diff_gap, diff_slit, diff_n,
            );
        }
        let mut glint_profs_buf = [0u8; 768];
        if read_cbv_bytes(rec, Pipe::Graphics, 0, 181, &mut glint_profs_buf) {
            frame_inputs::note_glint_profiles_cbv(&glint_profs_buf);
        }
        // Capture retail `TL_PS_PBR_MATERIAL_STANDARD` (`1cd9bc634417a981:0x4dbc-0x4df8`) live
        // albedo-free neutral diffuse reference reflectance `s0 = CBV[*scene + 0x1640][+0x40]` AND
        // BentCones specOcc curve `[roughSlope, visMin, visMax]` at `[+0x44..+0x50]` (entry 178).
        let mut alum_buf = [0u8; 0x50];
        if read_cbv_bytes(rec, Pipe::Graphics, 0, 178, &mut alum_buf) {
            let s0 = f32::from_le_bytes(alum_buf[0x40..0x44].try_into().unwrap());
            let rough_slope = f32::from_le_bytes(alum_buf[0x44..0x48].try_into().unwrap());
            let vis_min = f32::from_le_bytes(alum_buf[0x48..0x4C].try_into().unwrap());
            let vis_max = f32::from_le_bytes(alum_buf[0x4C..0x50].try_into().unwrap());
            frame_inputs::note_albedo_free_ref_scale(s0);
            frame_inputs::note_bent_cone_spec_curve(rough_slope, vis_min, vis_max);
        }
        (
            read_tex(rec, Pipe::Graphics, 0, 73),  // +0x0920 GBuffer0
            read_tex(rec, Pipe::Graphics, 0, 146), // +0x1240 GBuffer1
            read_tex(rec, Pipe::Graphics, 0, 94),  // +0x0BC0 GBuffer2
            read_tex(rec, Pipe::Graphics, 0, 125), // +0x0FA0 Extra3
            read_tex(rec, Pipe::Graphics, 0, 158), // +0x13C0 Extra4
            read_tex(rec, Pipe::Graphics, 0, 109), // +0x0DA0 GBuffer5 Wetness
            read_tex(rec, Pipe::Graphics, 0, 54),  // +0x06C0 Stencil
            read_tex(rec, Pipe::Graphics, 0, 160), // +0x1400 InteriorMask
            read_tex(rec, Pipe::Graphics, 0, 134), // +0x10C0 ScreenSpaceBentCones
            read_tex(rec, Pipe::Graphics, 0, 124), // +0x0F80 Depth
            read_buf_slice(rec, Pipe::Graphics, 0, 0),  // +0x0000 136B raster shadow table
            read_buf_slice(rec, Pipe::Graphics, 0, 45), // +0x05A0 48B SSS profiles
            read_buf_slice(rec, Pipe::Graphics, 0, 60).filter(|b| b.size >= 32 * 1024), // +0x0780 512B local lights
            read_buf_slice(rec, Pipe::Graphics, 0, 63).filter(|b| b.size >= 1024),      // +0x07E0 16B light colors
            [
                read_tex(rec, Pipe::Graphics, 0, 75).map(|t| t.resource.clone()),
                read_tex(rec, Pipe::Graphics, 0, 78).map(|t| t.resource.clone()),
                read_tex(rec, Pipe::Graphics, 0, 107).map(|t| t.resource.clone()),
                read_tex(rec, Pipe::Graphics, 0, 59).map(|t| t.resource.clone()),
            ],
        )
    };
    if hair_luts.iter().any(Option::is_some) {
        frame_inputs::note_hair_luts(hair_luts);
    }
    if let Some(ref bc) = bent_cones {
        static ONCE_BC_TEX: std::sync::Once = std::sync::Once::new();
        ONCE_BC_TEX.call_once(|| {
            // SAFETY: live D3D12 texture resource.
            let d = unsafe { bc.resource.GetDesc() };
            tracing::info!(
                bc_id = bc.id,
                width = d.Width,
                height = d.Height,
                fmt = d.Format.0,
                "RTXPT v2 captured live *scene+0x10C0 ScreenSpaceBentCones texture"
            );
        });
    }

    let Some(g0_tex) = g0 else {
        return InterceptAction::Continue;
    };
    // Match Classic `draw.rs:9975` (`latest_depth_title_for_gbuf0`): ALWAYS pair Stage 3 depth with
    // THIS draw's exact `g0_tex.id` & `render` size so planar mirror or secondary 6-MRT passes can
    // never hijack `t_RageDepth`! Fall back to `*scene + 0x06C0` (`st`, the exact D32_S8X24 depth
    // bound to this draw) before size-matched `mrt6` or `*scene + 0x0F80`.
    let mrt6_g0 = bridge::latest_gbuffer_mrt6_for_gbuf0(g0_tex.id, render);
    let st_depth = st
        .as_ref()
        .filter(|t| t.depth() && [t.title.width as u32, t.title.height] == render)
        .cloned();
    let mrt6_sz = if mrt6_g0.is_none() && st_depth.is_none() {
        bridge::latest_gbuffer_mrt6_for_size(render)
    } else {
        None
    };
    let depth_src = if mrt6_g0.is_some() {
        "mrt6_g0"
    } else if st_depth.is_some() {
        "scene_0x06C0"
    } else if mrt6_sz.is_some() {
        "mrt6_sz"
    } else {
        "scene_0x0F80"
    };
    let depth_tex = mrt6_g0
        .map(|g| g.depth)
        .or(st_depth)
        .or_else(|| mrt6_sz.map(|g| g.depth))
        .or_else(|| scene_depth.clone());
    let Some(depth_tex) = depth_tex else {
        return InterceptAction::Continue;
    };

    let color_title = bridge::register_tex(&color_tex) as usize;
    let depth_title = bridge::register_tex(&depth_tex) as usize;
    let frame_sig = execute::compute_stage3_frame_sig(color_title, depth_title, &cam_bytes);
    if !execute::try_claim_stage3_frame(frame_sig, fast_sig) {
        return InterceptAction::Skip;
    }

    bridge::note_camera_bytes(u64::from(depth_tex.id), true, cam_bytes, bridge::presented_frame() + 1);
    let e3_h = e3.as_ref().map_or(0, |t| bridge::register_tex(t) as usize);
    let e4_h = e4.as_ref().map_or(0, |t| bridge::register_tex(t) as usize);
    let w5_h = w5.as_ref().map_or(0, |t| bridge::register_tex(t) as usize);
    if e3_h != 0 && e4_h != 0 {
        frame_inputs::note_gbuf_extras(e3_h, e4_h, w5_h);
    }
    let st_h = st.as_ref().map_or(0, |t| bridge::register_tex(t) as usize);
    let im_h = im.as_ref().map_or(0, |t| bridge::register_tex(t) as usize);
    if st_h != 0 || im_h != 0 {
        frame_inputs::note_gbuf_interior(st_h, im_h);
    }

    let cur_frame = bridge::presented_frame() + 1;
    let vel_id = execute::latest_velocity_target(cur_frame);
    let motion_tex = (vel_id != 0).then(|| bridge::lookup_tex(vel_id as u64)).flatten();

    let mut used: Vec<Arc<Tex>> = Vec::with_capacity(12);
    let mut push_unique = |t: &Arc<Tex>| {
        if !used.iter().any(|u| u.id == t.id) {
            used.push(t.clone());
        }
    };
    push_unique(&color_tex);
    push_unique(&depth_tex);
    push_unique(&g0_tex);
    for opt in [&g1, &g2, &e3, &e4, &w5, &st, &im, &bent_cones, &motion_tex] {
        if let Some(t) = opt {
            push_unique(t);
        }
    }

    let has_s3_lights = s3_light_recs.is_some() && s3_light_cols.is_some();
    let s3_shadow_valid = shadow_tbl
        .as_ref()
        .filter(|b| b.size >= 136 && b.size.is_multiple_of(136))
        .cloned();
    let inputs = Stage3OpaqueInputs {
        render,
        view: cam_view,
        depth_title,
        frame_sig,
        primary_color: color_tex.resource.clone(),
        primary_depth: depth_tex.resource.clone(),
        primary_motion: motion_tex.as_ref().map(|t| t.resource.clone()),
        gbuf0: Some(g0_tex.resource.clone()),
        gbuf1: g1.as_ref().map(|t| t.resource.clone()),
        gbuf2: g2.as_ref().map(|t| t.resource.clone()),
        gbuf_extra3: e3.as_ref().map(|t| t.resource.clone()),
        gbuf_extra4: e4.as_ref().map(|t| t.resource.clone()),
        gbuf_wetness: w5.as_ref().map(|t| t.resource.clone()),
        gbuf_stencil: st.as_ref().map(|t| t.resource.clone()),
        gbuf_interior_mask: im.as_ref().map(|t| t.resource.clone()),
        gbuf_bent_cones: bent_cones.as_ref().map(|t| t.resource.clone()),
        s3_light_recs,
        s3_light_cols,
        s3_shadow_tbl: s3_shadow_valid,
    };

    let mut ok = false;
    // SAFETY: caller's contract; `aside_named` brings all `used` textures to `Layout::Home` (`COMMON`)
    // and passes the exact monotonic `Open::name` for submit-order descriptor patching.
    unsafe {
        rec.aside_named(&used, |aside_list, aside_name| {
            let v2 = V2List::new_named(aside_list, aside_name, &r.device, &r.views);
            if let Some(ref st_buf) = shadow_tbl
                && st_buf.size >= 136
                && st_buf.size.is_multiple_of(136)
            {
                frame_inputs::note_shadow_table(&v2, st_buf);
            }
            if let Some(ref sss_buf) = sss_prof
                && sss_buf.size >= 48
            {
                frame_inputs::note_sss_profiles(&v2, sss_buf.clone());
            }
            bridge::transition(&v2, &color_tex.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            ok = execute::run_stage3_opaque(&v2, inputs);
            bridge::transition(&v2, &color_tex.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
        });
    }
    if ok {
        static ONCE_S3: std::sync::Once = std::sync::Once::new();
        ONCE_S3.call_once(|| {
            // SAFETY: live D3D12 resource.
            let ddesc = unsafe { depth_tex.resource.GetDesc() };
            tracing::info!(
                ?render,
                depth_src,
                has_s3_lights,
                g0_id = g0_tex.id,
                depth_id = depth_tex.id,
                depth_fmt = ddesc.Format.0,
                depth_size = ?[ddesc.Width as u32, ddesc.Height],
                st_id = st.as_ref().map(|t| t.id),
                scene_depth_id = scene_depth.as_ref().map(|t| t.id),
                "RTXPT v2 Arch 2A (Native): Stage-3 opaque path tracing active"
            );
        });
        InterceptAction::Skip
    } else {
        execute::release_stage3_claim(frame_sig);
        InterceptAction::RebindAndContinue
    }
}

/// Captures live GTA VI GPU inputs (routing, attributes, sky, exposure, sun, clouds, 512B/16B/136B
/// local lights, Stage-2 material tables, hair LUTs, SSS profiles, water optics, stencil/interior)
/// directly inside `Recorder::dispatch`.
///
/// # Safety
/// Must be called from `Recorder::dispatch` right after `self.arguments(...)` with an open `list`.
pub(crate) unsafe fn on_dispatch(rec: &mut Recorder, list: &ID3D12GraphicsCommandList7, pipe: Pipe) {
    if !super::is_armed() {
        return;
    }
    let Some(hash) = rec.hashes()[0] else {
        return;
    };
    let r = rec.shared();
    let list_name = rec.last();
    let v2list = V2List::new_named(list, list_name, &r.device, &r.views);

    // 1a. Deferred G-buffer / *scene readers: Extra3 (+0x0FA0 = entry 125), Extra4 (+0x13C0 = entry 158),
    // GBuffer5 wetness (+0x0DA0 = entry 109), Stencil (+0x06C0 = entry 54), InteriorMask (+0x1400 = entry 160),
    // and 4 static Hair Dual-Scattering LUTs.
    if matches!(
        hash,
        0x002e_93a6_cc2a_a355
            | 0x07c9_3bfb_77fe_cebb
            | 0x0e64_f14f_ae06_0d04
            | 0x559d_9f01_84e1_5fe3
            | 0x96cc_b14e_f981_fd85
    ) {
        // SAFETY: caller's contract.
        unsafe {
            let e3 = read_tex(rec, pipe, 0, 125).map(|t| bridge::register_tex(&t) as usize).unwrap_or(0);
            let e4 = read_tex(rec, pipe, 0, 158).map(|t| bridge::register_tex(&t) as usize).unwrap_or(0);
            let w5 = read_tex(rec, pipe, 0, 109).map(|t| bridge::register_tex(&t) as usize).unwrap_or(0);
            if e3 != 0 || e4 != 0 || w5 != 0 {
                frame_inputs::note_gbuf_extras(e3, e4, w5);
            }
            let st_h = read_tex(rec, pipe, 0, 54).map(|t| bridge::register_tex(&t) as usize).unwrap_or(0);
            let im_h = read_tex(rec, pipe, 0, 160).map(|t| bridge::register_tex(&t) as usize).unwrap_or(0);
            if st_h != 0 || im_h != 0 {
                frame_inputs::note_gbuf_interior(st_h, im_h);
            }
            // Hair LUTs at *scene +0x0960 (75), +0x09C0 (78), +0x0D60 (107), +0x0760 (59)
            let h1 = read_tex(rec, pipe, 0, 75).map(|t| t.resource.clone());
            let h3 = read_tex(rec, pipe, 0, 78).map(|t| t.resource.clone());
            let h4 = read_tex(rec, pipe, 0, 107).map(|t| t.resource.clone());
            let h5 = read_tex(rec, pipe, 0, 59).map(|t| t.resource.clone());
            if h1.is_some() || h3.is_some() || h4.is_some() || h5.is_some() {
                frame_inputs::note_hair_luts([h1, h3, h4, h5]);
            }
            // Material tuning CBV (*scene + 0x2C0 = entry 22) + BentCones specOccStrength (+0x228) + POM depth scale (*scene + 0x300 = entry 24)
            let mut mt_buf = [0u8; 0x150];
            if read_cbv_bytes(rec, pipe, 0, 22, &mut mt_buf) {
                let rr = f32::from_le_bytes(mt_buf[0x124..0x128].try_into().unwrap());
                let ri = f32::from_le_bytes(mt_buf[0x12C..0x130].try_into().unwrap());
                let ir = f32::from_le_bytes(mt_buf[0x144..0x148].try_into().unwrap());
                frame_inputs::note_mat_tuning_cbv(rr, ri, ir);
            }
            let mut bc_buf = [0u8; 0x22C];
            if read_cbv_bytes(rec, pipe, 0, 22, &mut bc_buf) {
                let bc_str = f32::from_le_bytes(bc_buf[0x228..0x22C].try_into().unwrap());
                frame_inputs::note_bent_cone_spec_strength(bc_str);
            }
            let mut pom_buf = [0u8; 0x140];
            if read_cbv_bytes(rec, pipe, 0, 24, &mut pom_buf) {
                let pom = f32::from_le_bytes(pom_buf[0x134..0x138].try_into().unwrap());
                frame_inputs::note_pom_depth_scale(pom);
            }
        }
    }

    // 1b. Live GPU inverse pre-exposure buffer (`93cbd0fbe56c13e3`, `roots[0]` entry 4)
    if matches!(
        hash,
        0x78f5_4f95_839e_3adf | 0x93cb_d0fb_e56c_13e3 | 0x84ca_b312_955c_0693 | 0xf686_2e90_ad2e_032d
    ) {
        // SAFETY: caller's contract.
        if let Some(buf) = unsafe { read_buf_slice(rec, pipe, 0, 4) } {
            frame_inputs::note_inv_pre_exposure_named(list_name, buf.clone());
            frame_inputs::capture_inv_pre_exposure(&v2list, &buf);
            rec.note_worked();
        }
    }

    // 2. Live HDR Sky Cubemap (`06bb6e728c7c99bf` entry 126, `b48d48f8304e5bd3` entry 117)
    if hash == 0x06bb_6e72_8c7c_99bf {
        // SAFETY: caller's contract.
        if let Some(sky) = unsafe { read_tex(rec, pipe, 0, 126) } {
            frame_inputs::note_sky_cube_named(list_name, sky.resource.clone());
        }
    } else if hash == 0xb48d_48f8_304e_5bd3 {
        // SAFETY: caller's contract.
        if let Some(sky) = unsafe { read_tex(rec, pipe, 0, 117) } {
            frame_inputs::note_sky_cube_named(list_name, sky.resource.clone());
        }
    }

    // 3. Hero RT (`6d7fe7745ab9c6d8`): lock Near TLAS (entry 4 = +0x80), Far TLAS (entry 1 = +0x20,
    // dword 8 per `6d7fe7745ab9c6d8.compute.views`), 116B routing (`*scene` slot 0..96 where
    // `size >= 116*1024 && size % 116 == 0`), StudioPed material buffer (`*scene` entry 22),
    // and live title exposure (`*scene` entry 86 = 688*4).
    if hash == 0x6d7f_e774_5ab9_c6d8 {
        // SAFETY: caller's contract.
        unsafe {
            if let Some(far_va) = rec.structure_said(pipe, 1, 1) {
                static ONCE_FAR: std::sync::Once = std::sync::Once::new();
                ONCE_FAR.call_once(|| {
                    tracing::info!(far_va = format_args!("{far_va:#x}"), "RTXPT v2 (Native): locked FarSceneBVH (entry 1, +0x20)");
                });
                bridge::tlas::note_far_tlas(far_va);
            }
            if let Some(near_va) = rec.structure_said(pipe, 1, 4) {
                bridge::tlas::note_hero_tlas(near_va);
            }
            if let Some(exp_tex) = read_tex(rec, pipe, 0, 86) {
                frame_inputs::note_title_exposure(exp_tex.resource.clone());
                frame_inputs::capture_title_exposure(&v2list, &exp_tex.resource);
                rec.note_worked();
            }
            static ROUTING_SLOT: std::sync::atomic::AtomicU32 =
                std::sync::atomic::AtomicU32::new(u32::MAX);
            let mut try_routing = |slot: u32| -> bool {
                if let Some(routing) = read_buf_slice(rec, pipe, 0, slot)
                    && routing.size >= 116 * 1024
                    && routing.size.is_multiple_of(116)
                {
                    static ONCE_ROUTE: std::sync::Once = std::sync::Once::new();
                    ONCE_ROUTE.call_once(|| {
                        tracing::info!(
                            slot,
                            bytes = routing.size,
                            "RTXPT v2 (Native): locked 116B t_RageRouting table"
                        );
                    });
                    frame_inputs::snapshot_routing(&v2list, &routing);
                    rec.note_worked();
                    return true;
                }
                false
            };
            let cached = ROUTING_SLOT.load(std::sync::atomic::Ordering::Relaxed);
            if cached == u32::MAX || !try_routing(cached) {
                for slot in 0..96u32 {
                    if try_routing(slot) {
                        ROUTING_SLOT.store(slot, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                }
            }
            if let Some(spm) = read_buf_slice(rec, pipe, 0, 22)
                && spm.size >= 3840
                && spm.size.is_multiple_of(3840)
            {
                frame_inputs::note_studio_ped_mat(&v2list, spm);
                rec.note_worked();
            }
        }
    }

    // 3b. RTGI V-buffer gather passes + unskipped `CS_AlphaIrradianceVolume` (`36f04a4e`):
    //     1D tint tables (`*scene` entry 36 = 48B `t_EntityTintTable`, entry 29 = 8B `t_TintRowTable`).
    //     Snapshot into 16B-aligned GPU ring buffers + `rec.note_worked()` so skipped compute lists
    //     always submit and commit Frame-N bindings (`BUG-39`/`BUG-40`)!
    if matches!(
        hash,
        0x3592_426e_3e91_42d8
            | 0xb58e_b3ca_6ee4_6427
            | 0xaeb9_3e08_8825_0bd3
            | 0xa74a_0746_279f_960d
            | 0x36f0_4a4e_d0ad_1d9b
    ) {
        // SAFETY: caller's contract.
        unsafe {
            let et = read_buf_slice(rec, pipe, 0, 36)
                .filter(|b| b.size >= 48 && b.size.is_multiple_of(48));
            let tr = read_buf_slice(rec, pipe, 0, 29)
                .filter(|b| b.size >= 8 && b.size.is_multiple_of(8));
            let mut snapped = false;
            if let Some(ref e) = et {
                snapped |= frame_inputs::snapshot_entity_tint(&v2list, e);
            }
            if let Some(ref r) = tr {
                snapped |= frame_inputs::snapshot_tint_rows(&v2list, r);
            }
            if snapped {
                static ONCE_TINT_SNAP: std::sync::Once = std::sync::Once::new();
                ONCE_TINT_SNAP.call_once(|| {
                    tracing::info!(
                        hash = format_args!("{hash:016x}"),
                        ent_bytes = et.as_ref().map_or(0, |b| b.size),
                        ent_off16 = et.as_ref().map_or(0, |b| b.offset & 15),
                        row_bytes = tr.as_ref().map_or(0, |b| b.size),
                        row_off16 = tr.as_ref().map_or(0, |b| b.offset & 15),
                        "RTXPT v2 snapped live 16B-aligned 1D tint tables (t39/t40)"
                    );
                });
                rec.note_worked();
            }
        }
    }

    // 3c. Stage-2 unified GPU material tables (`*scene +0x0A20/+0x0560/+0x0A00/+0x0900/+0x05A0/+0x0580/+0x04C0`)
    // BUG-65/66/39 (retail `230256e20bfd61ab` & `58a085bb`): On Stage-2 resolve shaders, `*scene`
    // entry 36 (`+0x0480`) is 116B `t_RageRouting` (`1,900,544` B), NOT `t_EntityTintTable`!
    // Real 48B `t_EntityTintTable` is entry 83 (`+0x0A60`) and 8B `t_TintRowTable` is entry 68 (`+0x0880`)!
    if (super::decomm_bits_for(hash) & super::DECOMM_COMPUTE_STAGE2_MAT) != 0 {
        // SAFETY: caller's contract.
        unsafe {
            let et = read_buf_slice(rec, pipe, 0, 83)
                .filter(|b| b.size >= 48 && b.size.is_multiple_of(48));
            let tr = read_buf_slice(rec, pipe, 0, 68)
                .filter(|b| b.size >= 8 && b.size.is_multiple_of(8));
            let mut worked = false;
            if let Some(ref e) = et {
                worked |= frame_inputs::snapshot_entity_tint(&v2list, e);
            }
            if let Some(ref r) = tr {
                worked |= frame_inputs::snapshot_tint_rows(&v2list, r);
            }
            if let Some(mat_heap) = read_buf_slice(rec, pipe, 0, 81)
                && et.is_some()
            {
                let vpm = read_buf_slice(rec, pipe, 0, 43);
                let vin = read_buf_slice(rec, pipe, 0, 72);
                if vpm.is_some() && vin.is_some() {
                    let tables = Stage2MatTables {
                        mat_heap: Some(mat_heap),
                        veh_paint_mat: vpm,
                        veh_paint_flags: read_buf_slice(rec, pipe, 0, 80),
                        veh_inst: vin,
                        veh_decal: read_buf_slice(rec, pipe, 0, 45),
                        entity_emissive: read_buf_slice(rec, pipe, 0, 44),
                        ped_tint_2d: read_buf_slice(rec, pipe, 0, 38),
                        strides: [76, 100, 1580, 64, 24, 48],
                    };
                    frame_inputs::note_stage2_mat_tables(&v2list, tables);
                    worked = true;
                }
            }
            if worked {
                rec.note_worked();
            }
        }
    }

    // 3d. Opaque RT shadow-card tracers (6) + primary RT sun shadow passes (18 `RTShadowTrace32` variants):
    // capture 68B `t_RageAttributes` (`*scene` entry 1), 32B `t_RageShadowCards` (`*scene` entry 21),
    // StudioPed (`*scene` entry 22), SSS profiles (`*scene` entry 20), and dual sun-cone CBV (`*scene` entry 70).
    let is_opaque_shadow_card_tracer = matches!(
        hash,
        0x1782_9ac7_1aab_4e8d
            | 0xa1b2_0bc4_7e3c_9597
            | 0xafee_a48b_bb99_13ad
            | 0xe8c9_6235_8d86_2e3f
            | 0x8816_46f6_29ed_5b13
            | 0xb1e1_f8b5_8b12_a8bb
    );
    let is_rt_sun_shadow = matches!(
        hash,
        0x1250_dc06_56b3_c091
            | 0x2219_25bf_9ed4_e06e
            | 0x7ec1_22fc_9eed_f367
            | 0xd50c_03da_6d93_5d87
            | 0xf656_e96a_62bb_116b
            | 0x693d_1d78_7d4a_22eb
            | 0x22f3_f0f7_4693_bff9
            | 0x9701_445d_b7a7_e2f9
            | 0x9ad3_5778_22ed_8af2
            | 0xa41f_0b55_3a07_e79d
            | 0xffd9_788b_a9fe_c033
            | 0xfb51_5ca9_5d69_4c18
            | 0x43ce_3255_529b_200a
            | 0xe9c3_9e7e_fe3c_508d
            | 0xc2d3_fdef_fa83_9418
            | 0x534b_3645_dd34_4ab2
            | 0x8137_8347_8ebb_80e6
            | 0xa96b_b7e1_9625_fc8d
    );
    if is_opaque_shadow_card_tracer || is_rt_sun_shadow {
        // SAFETY: caller's contract.
        unsafe {
            if let Some(attrs) = read_buf_slice(rec, pipe, 0, 1)
                .filter(|b| b.size >= 68 && b.size.is_multiple_of(68))
            {
                frame_inputs::snapshot_attributes(&v2list, &attrs);
                rec.note_worked();
            }
            if let Some(cards) = read_buf_slice(rec, pipe, 0, 21)
                .filter(|b| b.size >= 32 * 1024 && b.size.is_multiple_of(32))
            {
                frame_inputs::snapshot_shadow_cards(&v2list, &cards);
                rec.note_worked();
            }
            if let Some(spm) = read_buf_slice(rec, pipe, 0, 22)
                .filter(|b| b.size >= 3840 && b.size.is_multiple_of(3840))
            {
                frame_inputs::note_studio_ped_mat(&v2list, spm);
            }
            if is_rt_sun_shadow
                && let Some(sss) = read_buf_slice(rec, pipe, 0, 20)
                && sss.size >= 48
            {
                frame_inputs::note_sss_profiles(&v2list, sss);
                rec.note_worked();
            }
            let cone_buf = read_buf_slice(rec, pipe, 0, 70);
            let mut cone_cpu: Option<[u8; 32]> = None;
            if cone_buf.is_none() {
                let mut tmp = [0u8; 208];
                if read_cbv_bytes(rec, pipe, 0, 70, &mut tmp) {
                    let mut c = [0u8; 32];
                    c.copy_from_slice(&tmp[176..208]);
                    cone_cpu = Some(c);
                }
            }
            if cone_buf.is_some() || cone_cpu.is_some() {
                frame_inputs::capture_sun_cone(&v2list, cone_buf.as_ref(), cone_cpu);
                rec.note_worked();
            }
        }
    }

    // 3e. Water transmission volumetrics (`5dc3b25986622949`) & water trans 2D (`cad2edef5ecea3ba`)
    // & aerial transmittance 2D (`577248728544d74b` / `e9f044cc2135ac16`).
    if hash == 0xcad2_edef_5ece_a3ba {
        // `roots[1] + 24*4` (`+0x60`) = entry 3 = `t_WaterTrans2D` (`t426`, half-res RGBA16F).
        // SAFETY: caller's contract.
        if let Some(wt) = unsafe { read_tex(rec, pipe, 1, 3) } {
            static ONCE_WT2D: std::sync::Once = std::sync::Once::new();
            ONCE_WT2D.call_once(|| {
                tracing::info!(
                    width = wt.title.width,
                    height = wt.title.height,
                    fmt = wt.title.format,
                    "RTXPT v2 (Native): captured t_WaterTrans2D (cad2edef5ecea3ba entry 3)"
                );
            });
            frame_inputs::note_water_trans_2d(wt.resource.clone());
        }
    } else if matches!(hash, 0x5772_4872_8544_d74b | 0xe9f0_44cc_2135_ac16) {
        // SAFETY: caller's contract.
        if let Some(at) = unsafe { read_tex(rec, pipe, 1, 3) } {
            frame_inputs::note_aerial_trans_2d(at.resource.clone());
        }
    } else if hash == 0x5dc3_b259_8662_2949 {
        // Match Classic `draw.rs:6556-6658` 1:1: live GPU `cb14` (+0x0980) with CPU fallback,
        // 4 Leonida Keys optical biome maps, sane optical defaults, and `valid = has_maps && has_cb16`.
        // SAFETY: caller's contract.
        unsafe {
            let near_s = read_tex(rec, pipe, 0, 51).map(|t| t.resource.clone()); // +0x0660
            let far_s = read_tex(rec, pipe, 0, 34).map(|t| t.resource.clone());  // +0x0440
            let near_t = read_tex(rec, pipe, 0, 72).map(|t| t.resource.clone()); // +0x0900
            let far_t = read_tex(rec, pipe, 0, 31).map(|t| t.resource.clone());  // +0x03E0
            let has_maps = near_s.is_some() && far_s.is_some() && near_t.is_some() && far_t.is_some();
            let cb14_gpu = read_buf_slice(rec, pipe, 0, 76).filter(|b| b.size >= 0x75C); // +0x0980
            let mut cb14_raw = [0u8; 0x5C];
            let mut has_cb14_cpu = false;
            if cb14_gpu.is_none() {
                let mut cb14_full = [0u8; 0x75C];
                if read_cbv_bytes(rec, pipe, 0, 76, &mut cb14_full) {
                    cb14_raw.copy_from_slice(&cb14_full[0x700..0x75C]);
                    has_cb14_cpu = true;
                }
            }
            let mut cb16 = [0u8; 32];
            let has_cb16 = read_cbv_bytes(rec, pipe, 0, 78, &mut cb16);
            if cb14_gpu.is_some() || has_cb14_cpu {
                let f32_at = |buf: &[u8], off: usize| -> f32 {
                    f32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]))
                };
                let u32_at = |buf: &[u8], off: usize| -> u32 {
                    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]))
                };
                let mut far_bounds = [0.0f32; 4];
                let mut near_bounds = [0.0f32; 4];
                if has_cb16 {
                    for i in 0..4 {
                        far_bounds[i] = f32_at(&cb16, i * 4);
                        near_bounds[i] = f32_at(&cb16, 16 + i * 4);
                    }
                }
                let raw_flags = u32_at(&cb14_raw, 0x3C);
                let raw_sc_s = [f32_at(&cb14_raw, 0x30), f32_at(&cb14_raw, 0x34), f32_at(&cb14_raw, 0x38)];
                let raw_sc_t = [f32_at(&cb14_raw, 0x40), f32_at(&cb14_raw, 0x44), f32_at(&cb14_raw, 0x48)];
                let raw_ovr_s = [f32_at(&cb14_raw, 0x00), f32_at(&cb14_raw, 0x04), f32_at(&cb14_raw, 0x08)];
                let raw_ovr_t = [f32_at(&cb14_raw, 0x10), f32_at(&cb14_raw, 0x14), f32_at(&cb14_raw, 0x18)];
                let raw_g = [f32_at(&cb14_raw, 0x50), f32_at(&cb14_raw, 0x54), f32_at(&cb14_raw, 0x58)];
                let cb14_sane = has_cb14_cpu
                    && raw_flags <= 0xFFFF
                    && raw_sc_s.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 100.0)
                    && raw_sc_t.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 100.0)
                    && raw_g.iter().all(|v| v.is_finite() && v.abs() <= 1.0);
                let has_cb14_gpu = cb14_gpu.is_some();
                let optics = WaterOptics {
                    valid: has_maps && has_cb16,
                    near_s,
                    far_s,
                    near_t,
                    far_t,
                    far_bounds,
                    near_bounds,
                    cb14_gpu,
                    scale_s: if cb14_sane { raw_sc_s } else { [1.0, 1.0, 1.0] },
                    flags: if cb14_sane { raw_flags } else { 8u32 },
                    scale_t: if cb14_sane { raw_sc_t } else { [1.0, 1.0, 1.0] },
                    ovr_s: if cb14_sane { raw_ovr_s } else { [0.0; 3] },
                    ovr_blend: if cb14_sane { f32_at(&cb14_raw, 0x0C) } else { 0.0 },
                    ovr_t: if cb14_sane { raw_ovr_t } else { [0.0; 3] },
                    g_rgb: if cb14_sane { raw_g } else { [0.65, 0.65, 0.65] },
                };
                if optics.valid {
                    static ONCE_WATER_OPT: std::sync::Once = std::sync::Once::new();
                    ONCE_WATER_OPT.call_once(|| {
                        tracing::info!(
                            has_cb14_gpu,
                            cb14_sane,
                            flags = optics.flags,
                            near_bounds = ?optics.near_bounds,
                            far_bounds = ?optics.far_bounds,
                            "RTXPT v2 (Native): captured live water optical tables (cb14 + 4 biome maps)"
                        );
                    });
                }
                frame_inputs::note_water_optics(optics);
            }
        }
    }

    // 4. Primary lighting anchor (`2561af9577c47289`):
    //    - `s0`: `roots[1]` entry 0 (`*table`)
    //    - `s48`: `*scene` entry 48, `s61`: `*scene` entry 61
    //    - `s15` (cloud projection matrix): `roots[1]` entry 15 (`+528` = 48B matrix)
    //    - `sun_lut`: `*scene` entry 212, `cloud_shadow`: `*scene` entry 172
    //    - `shadow_tbl` (136B): `*scene` entry 0
    //    - `light_recs` (512B): `*scene` entry 60, `light_cols` (16B): `*scene` entry 63
    //    - `compute_eye` (`-cb0[+0xC0..+0xCC]`): `roots[1]` entry 16
    static LAST_2561_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if hash == 0x2561_af95_77c4_7289 {
        LAST_2561_FRAME.store(bridge::presented_frame().max(1), std::sync::atomic::Ordering::Relaxed);
        // SAFETY: caller's contract.
        unsafe {
            let s0 = read_buf_slice(rec, pipe, 1, 0);
            let s48 = read_buf_slice(rec, pipe, 0, 48);
            let s61 = read_buf_slice(rec, pipe, 0, 61);
            let shadow_tbl = read_buf_slice(rec, pipe, 0, 0);
            let light_recs = read_buf_slice(rec, pipe, 0, 60).filter(|b| b.size >= 32 * 1024);
            let light_cols = read_buf_slice(rec, pipe, 0, 63).filter(|b| b.size >= 1024);
            let cloud_mat = read_buf_slice(rec, pipe, 1, 15);
            let mut s15_cpu: Option<[u8; 48]> = None;
            if cloud_mat.is_none() {
                let mut s15_buf = [0u8; 576];
                if read_cbv_bytes(rec, pipe, 1, 15, &mut s15_buf) {
                    let mut rows = [0u8; 48];
                    rows.copy_from_slice(&s15_buf[528..576]);
                    s15_cpu = Some(rows);
                }
            }
            if let Some(sun_lut) = read_tex(rec, pipe, 0, 212) {
                frame_inputs::capture_sun_trans_lut(&v2list, &sun_lut.resource);
                rec.note_worked();
            }
            if let Some(cloud_tex) = read_tex(rec, pipe, 0, 172) {
                frame_inputs::note_cloud_shadow_named(list_name, cloud_tex.resource.clone());
                frame_inputs::capture_cloud_shadow_probe(&v2list, &cloud_tex.resource);
                rec.note_worked();
            }
            let mut cam_cb = [0u8; 0xD0];
            let compute_eye = if read_cbv_bytes(rec, pipe, 1, 16, &mut cam_cb) {
                let ex = -f32::from_le_bytes(cam_cb[0xC0..0xC4].try_into().unwrap());
                let ey = -f32::from_le_bytes(cam_cb[0xC4..0xC8].try_into().unwrap());
                let ez = -f32::from_le_bytes(cam_cb[0xC8..0xCC].try_into().unwrap());
                if ex.is_finite()
                    && ey.is_finite()
                    && ez.is_finite()
                    && (ex.abs() + ey.abs() + ez.abs()) > 1e-4
                {
                    Some([ex, ey, ez])
                } else {
                    None
                }
            } else {
                None
            };
            static ONCE_2561: std::sync::Once = std::sync::Once::new();
            ONCE_2561.call_once(|| {
                tracing::info!(
                    has_s0 = s0.is_some(),
                    s0_size = s0.as_ref().map_or(0, |b| b.size),
                    has_s48 = s48.is_some(),
                    s48_size = s48.as_ref().map_or(0, |b| b.size),
                    has_s61 = s61.is_some(),
                    has_s15 = cloud_mat.is_some() || s15_cpu.is_some(),
                    has_compute_eye = compute_eye.is_some(),
                    ?compute_eye,
                    "RTXPT v2 (Native): first observed 2561af9577c47289 dispatch"
                );
            });
            frame_inputs::capture_lighting_buffers(
                &v2list,
                s0.as_ref(),
                s48.as_ref(),
                s61.as_ref(),
                cloud_mat.as_ref(),
                s15_cpu,
                light_recs.as_ref(),
                light_cols.as_ref(),
                None,
                shadow_tbl.as_ref(),
                compute_eye,
            );
            rec.note_worked();
        }
    }

    // 4b. Frame-0 volumetric-fog sun fallback (`6871d6e4b3ac9a10` / `a10179ab7eda0dc3`)
    if matches!(hash, 0x6871_d6e4_b3ac_9a10 | 0xa101_79ab_7eda_0dc3) {
        let now = bridge::presented_frame();
        let last_2561 = LAST_2561_FRAME.load(std::sync::atomic::Ordering::Relaxed);
        if last_2561 == 0 || now.saturating_sub(last_2561) > 4 {
            // SAFETY: caller's contract.
            unsafe {
                let s0 = read_buf_slice(rec, pipe, 1, 0);
                let s48 = read_buf_slice(rec, pipe, 0, 12);
                let s61 = read_buf_slice(rec, pipe, 0, 17);
                frame_inputs::capture_lighting_buffers(
                    &v2list,
                    s0.as_ref(),
                    s48.as_ref(),
                    s61.as_ref(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
                rec.note_worked();
            }
        }
    }
}
