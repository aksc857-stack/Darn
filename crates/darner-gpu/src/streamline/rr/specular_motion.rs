//! Specular motion vectors for Ray Reconstruction: the reprojection of the virtual reflection
//! point. The visible-secondary and native-history variants are diagnostics.

#[cfg(feature = "diagnostics")]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{View, convert};
use crate::host::HostList;

#[cfg(feature = "diagnostics")]
mod native;
#[cfg(feature = "diagnostics")]
pub(in crate::streamline) use native::record_native;

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32_FLOAT;
const NORMAL_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

const SOURCE: &str = r#"
#ifdef DYNAMIC
#define RS "RootConstants(num32BitConstants=60, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0, numDescriptors=4))"
#else
#define RS "RootConstants(num32BitConstants=44, b0), DescriptorTable(SRV(t0, numDescriptors=5), UAV(u0)), UAV(u1), UAV(u2)"
#endif
cbuffer Constants : register(b0) {
    uint2 size;
    float2 motion_scale;
    float2 jitter;
    float depth_bias;
    float depth_scale;
    float2 projection_scale;
    float2 rough_range;
    row_major float4x4 clip_to_previous;
#ifdef DYNAMIC
    float2 previous_jitter;
    float previous_depth_bias;
    float previous_depth_scale;
    float2 previous_projection_scale;
    uint has_history;
    uint vectors_jittered;
    row_major float3x3 world_to_current;
    row_major float3x3 world_to_previous;
#else
    row_major float3x4 world_to_view;
    float3 eye_step;
    // The texels of the hit words; 0: none, no reflected object's motion is read.
    uint hit_texels;
#endif
};
Texture2D<float> depth_in : register(t0);
Texture2D<float2> motion_in : register(t1);
Texture2D<float> hit_distance_in : register(t2);
Texture2D<float4> normal_in : register(t3);
RWTexture2D<float2> motion_out : register(u0);
static const float2 ndc_to_uv = float2(0.5, -0.5);

// `moved`: where the virtual point was at the upscaling before, from where it is, in view axes.
float2 virtual_motion(uint2 texel, float hardware_depth, float distance, float2 primary, float3 moved) {
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    // The inverse projection maps this clip point to a direction with world w = 0.
    float4 clip = float4(ndc, -depth_bias, 1.0);
    if (distance != 65504.0 && distance != asfloat(0x7f7fffff)) {
        if (!isfinite(distance) || distance <= 0.0 || distance >= 65504.0
                || !isfinite(hardware_depth) || hardware_depth < 0.0 || hardware_depth > 1.0) {
            return primary;
        }
        float primary_z = depth_scale / (hardware_depth + depth_bias);
        if (!isfinite(primary_z) || primary_z <= 0.0) {
            return primary;
        }
        float ray_length = length(float3(ndc / projection_scale, 1.0));
        float virtual_z = primary_z + distance / ray_length;
        clip = float4(ndc * virtual_z, depth_scale - depth_bias * virtual_z, virtual_z)
            + float4(moved.xy * projection_scale, moved.z * depth_bias, -moved.z);
    }
    float4 previous = mul(clip, clip_to_previous);
    if (!all(isfinite(previous)) || previous.w <= 1e-6) {
        return primary;
    }
    float2 delta = previous.xy / previous.w - ndc;
#ifdef DYNAMIC
    if (vectors_jittered != 0) {
        delta += jitter - previous_jitter;
    }
#endif
    float2 motion = delta * ndc_to_uv / motion_scale;
    return all(isfinite(motion)) ? motion : primary;
}

#ifdef DYNAMIC
Texture2D<float> previous_depth_in : register(t4);
Texture2D<float4> previous_normal_in : register(t5);
RWTexture2D<float> depth_history : register(u1);
RWTexture2D<float4> normal_history : register(u2);
RWTexture2D<uint> source_out : register(u3);

float view_depth(float hardware_depth, float bias, float scale) {
    float z = scale / (hardware_depth + bias);
    return isfinite(hardware_depth) && hardware_depth >= 0.0 && hardware_depth <= 1.0
        && isfinite(z) && z > 0.0 ? z : 0.0;
}

bool valid_normal(float3 n) {
    float length_sq = dot(n, n);
    return isfinite(length_sq) && length_sq >= 0.8 && length_sq <= 1.2;
}

bool smooth_plane(float4 n) {
    return valid_normal(n.xyz) && isfinite(n.w) && n.w >= 0.0 && n.w <= 0.14;
}

float3 view_position(float2 ndc, float z, float2 scale) {
    return float3(ndc * z / scale, -z);
}

bool matches_depth(float expected, float observed) {
    return isfinite(expected) && expected > 0.0 && observed > 0.0
        && abs(expected - observed) <= max(0.06, 0.015 * expected);
}

bool raster_texel(float2 ndc, float2 offset, out int2 texel) {
    float2 uv = (ndc - offset) * ndc_to_uv + 0.5;
    if (!all(isfinite(uv)) || any(uv < 0.0) || any(uv >= 1.0)) {
        texel = 0;
        return false;
    }
    texel = int2(uv * size);
    return true;
}

float2 previous_ndc(float2 current_ndc, float2 primary) {
    float2 delta = primary * motion_scale / ndc_to_uv;
    return current_ndc + delta + (vectors_jittered != 0 ? previous_jitter - jitter : 0.0);
}

float expected_previous_depth(float2 ndc, float z) {
    return mul(float4(ndc * z, depth_scale - depth_bias * z, z), clip_to_previous).w;
}

bool reflected_motion(float2 ndc, float2 old_plane_ndc, float2 old_hit_ndc, float old_plane_z,
        float old_hit_z, float3 old_plane_normal, out float2 motion) {
    motion = 0;
    float3 plane = view_position(old_plane_ndc, old_plane_z, previous_projection_scale);
    float3 hit = view_position(old_hit_ndc, old_hit_z, previous_projection_scale);
    float3 vec = hit - plane;
    if (dot(vec, old_plane_normal) <= 0.025 || dot(-plane, old_plane_normal) <= 0.0) {
        return false;
    }
    float3 virtual_hit = plane + reflect(vec, old_plane_normal);
    if (!all(isfinite(virtual_hit)) || virtual_hit.z >= -1e-6) {
        return false;
    }
    float2 delta = virtual_hit.xy * previous_projection_scale / -virtual_hit.z - ndc;
    if (vectors_jittered != 0) {
        delta += jitter - previous_jitter;
    }
    motion = delta * ndc_to_uv / motion_scale;
    return all(isfinite(motion));
}

uint visible_reflection(uint2 texel, float hardware_depth, float distance, float2 primary,
        float4 normal, out float2 motion) {
    motion = 0;
    if (has_history == 0) return 0;
    if (!isfinite(distance) || distance <= 0.04 || distance >= 65504.0) return 2;
    if (!smooth_plane(normal)) return 3;
    float z = view_depth(hardware_depth, depth_bias, depth_scale);
    if (z <= 0.0) {
        return 4;
    }
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    float3 plane = view_position(ndc, z, projection_scale);
    float3 normal_view = mul(normalize(normal.xyz), world_to_current);
    float3 ray = normalize(plane);
    if (dot(ray, normal_view) >= -0.05) {
        return 5;
    }
    float3 hit = plane + reflect(ray, normal_view) * distance;
    if (!all(isfinite(hit)) || hit.z >= -1e-6) {
        return 6;
    }
    float2 hit_ndc = hit.xy * projection_scale / -hit.z;
    int2 hit_texel;
    if (!raster_texel(hit_ndc, jitter, hit_texel)) return 6;
    if (all(abs(hit_texel - int2(texel)) <= 1)) return 7;
    float hit_z = view_depth(depth_in.Load(int3(hit_texel, 0)), depth_bias, depth_scale);
    float3 hit_normal = normal_in.Load(int3(hit_texel, 0)).xyz;
    float2 hit_motion = motion_in.Load(int3(hit_texel, 0));
    if (!matches_depth(-hit.z, hit_z)) return 8;
    if (!valid_normal(hit_normal) || !all(isfinite(hit_motion))
            || dot(mul(hit_normal, world_to_current), plane - hit) <= 0.0) {
        return 9;
    }
    float2 old_plane_ndc = previous_ndc(ndc, primary);
    float2 old_hit_ndc = previous_ndc(hit_ndc, hit_motion);
    int2 old_plane_texel, old_hit_texel;
    if (!raster_texel(old_plane_ndc, previous_jitter, old_plane_texel)
            || !raster_texel(old_hit_ndc, previous_jitter, old_hit_texel)
            || all(abs(old_hit_texel - old_plane_texel) <= 1)) {
        return 10;
    }
    float old_plane_z = view_depth(previous_depth_in.Load(int3(old_plane_texel, 0)), previous_depth_bias, previous_depth_scale);
    float old_hit_z = view_depth(previous_depth_in.Load(int3(old_hit_texel, 0)), previous_depth_bias, previous_depth_scale);
    float4 old_plane_normal = previous_normal_in.Load(int3(old_plane_texel, 0));
    float3 old_hit_normal = previous_normal_in.Load(int3(old_hit_texel, 0)).xyz;
    if (!matches_depth(expected_previous_depth(ndc, z), old_plane_z)
            || !matches_depth(expected_previous_depth(hit_ndc, hit_z), old_hit_z)) return 11;
    if (!smooth_plane(old_plane_normal) || !valid_normal(old_hit_normal)
            || dot(normalize(normal.xyz), normalize(old_plane_normal.xyz)) < 0.95
            || dot(normalize(hit_normal), normalize(old_hit_normal)) < 0.9) {
        return 12;
    }
    return reflected_motion(ndc, old_plane_ndc, old_hit_ndc, old_plane_z, old_hit_z,
        mul(normalize(old_plane_normal.xyz), world_to_previous), motion) ? 1 : 13;
}
#endif

#ifndef DYNAMIC
Texture2D<float> scene_depth_in : register(t4);
// Three words a texel of the reflection trace's hits (read only).
RWByteAddressBuffer hit_words : register(u1);
// `object_motion.rs`: the count, then each instance's transform now and at the upscaling before.
RWByteAddressBuffer instance_pairs : register(u2);

// The step of the mirror image of the point the texel's reflection ray hit, back to the upscaling
// before, in view axes: the hit instance's own motion, mirrored at the reflecting surface (after
// RTXPT, Rtxpt/Shaders/PathTracer/PathTracerDenoisingLayersHandleHit.hlsli:275-291). Zero where
// the instance rests, behind glass, and where there is no hit.
float3 reflected_object_motion(uint2 texel, float hardware_depth, float distance, float3 world_normal) {
    if (hit_texels == 0 || !(distance > 0.0) || distance >= 65504.0
            || scene_depth_in.Load(int3(texel, 0)) != hardware_depth) {
        return 0.0;
    }
    // (Each read lies inside its buffer whatever the compiler does with the tests around it: the
    // pairs hold 32768 instances.)
    uint3 hit = hit_words.Load3(12 * min(texel.y * size.x + texel.x, max(hit_texels, 1) - 1));
    uint instance = hit.y >> 17;
    if ((hit.z & 0xa0000000) != 0x80000000 || instance >= instance_pairs.Load(0)) {
        return 0.0;
    }
    float z = depth_scale / (hardware_depth + depth_bias);
    float3x3 to_view = (float3x3)world_to_view;
    float3 normal = mul(world_normal, to_view);
    float squared = dot(normal, normal);
    if (!isfinite(z) || z <= 0.0 || !(squared > 0.5)) {
        return 0.0;
    }
    normal /= sqrt(squared);
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    float3 surface = float3(ndc * z / projection_scale, -z);
    float3 ray = normalize(surface);
    if (dot(ray, normal) >= 0.0) {
        return 0.0;
    }
    // The hit, from the eye in world axes: the space of the top level's instances.
    float3 at = mul(to_view, surface + reflect(ray, normal) * distance);
    uint pair = 16 + 96 * instance;
    float4 now[3], before[3];
    for (uint r = 0; r < 3; ++r) {
        now[r] = asfloat(instance_pairs.Load4(pair + 16 * r));
        before[r] = asfloat(instance_pairs.Load4(pair + 48 + 16 * r));
    }
    float3 offset = at - float3(now[0].w, now[1].w, now[2].w);
    float3 c0 = cross(now[1].xyz, now[2].xyz);
    float volume = dot(now[0].xyz, c0);
    if (!(abs(volume) > 1e-12)) {
        return 0.0;
    }
    float3 local = (c0 * offset.x + cross(now[2].xyz, now[0].xyz) * offset.y + cross(now[0].xyz, now[1].xyz) * offset.z) / volume;
    float3 was = float3(dot(before[0].xyz, local) + before[0].w, dot(before[1].xyz, local) + before[1].w,
        dot(before[2].xyz, local) + before[2].w);
    float3 shift = was - at + eye_step;
    float reach = length(shift);
    if (!(reach > 1e-4 * (1.0 + length(at))) || reach > 4.0) {
        return 0.0;
    }
    float3 seen = mul(shift, to_view);
    return seen - 2.0 * normal * dot(normal, seen);
}

// The mean distance of the 5x5 neighbours on the same surface (depth within 2 %, normals within
// 25 degrees), after RTXPT's DenoiseSpecHitT (Rtxpt/ProcessingPasses/DenoisingGuidesBaker.hlsl:61-125):
// one sampled ray per pixel gives each pixel its own distance, and the vectors made from them
// differ from pixel to pixel. A pixel without a distance takes the neighbours' mean. The far value
// wins where most neighbours have it.
float neighbourhood_distance(int2 texel, float hardware_depth, float3 n, float distance) {
    float z = depth_scale / (hardware_depth + depth_bias);
    if (!isfinite(z) || z <= 0.0 || dot(n, n) < 0.5) {
        return distance;
    }
    float sum = 0.0;
    uint count = 0;
    uint far = 0;
    for (int dy = -2; dy <= 2; ++dy) {
        for (int dx = -2; dx <= 2; ++dx) {
            int2 at = texel + int2(dx, dy);
            if (any(at < 0) || any(at >= int2(size))) {
                continue;
            }
            float d = hit_distance_in.Load(int3(at, 0));
            if (!(d > 0.05)) {
                continue;
            }
            float zq = depth_scale / (depth_in.Load(int3(at, 0)) + depth_bias);
            float3 nq = normal_in.Load(int3(at, 0)).xyz;
            if (!isfinite(zq) || abs(zq - z) > 0.02 * z || dot(n, nq) < 0.9 * sqrt(dot(n, n) * dot(nq, nq))) {
                continue;
            }
            if (d >= 65504.0) {
                ++far;
            } else {
                sum += d;
                ++count;
            }
        }
    }
    if (far > count) {
        return 65504.0;
    }
    return count > 0 ? sum / count : distance;
}
#endif

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) {
        return;
    }
    float2 primary = motion_in.Load(int3(id.xy, 0));
    bool primary_valid = all(isfinite(primary));
    primary = primary_valid ? primary : 0.0;
    float depth = depth_in.Load(int3(id.xy, 0));
    float distance = hit_distance_in.Load(int3(id.xy, 0));
    float4 normal = normal_in.Load(int3(id.xy, 0));
#ifdef DYNAMIC
    depth_history[id.xy] = depth;
    normal_history[id.xy] = normal;
    float2 motion = 0;
    uint source = primary_valid ? visible_reflection(id.xy, depth, distance, primary, normal, motion) : 0;
    source_out[id.xy] = source;
    if (source == 1) {
        motion_out[id.xy] = motion;
        return;
    }
    bool environment = distance == 65504.0 || distance == asfloat(0x7f7fffff);
    if (!environment && !smooth_plane(normal)) {
        motion_out[id.xy] = primary;
        return;
    }
#else
    // Roughness from rough_range.x to rough_range.y moves from the virtual-point motion to the
    // surface motion.
    float surface = rough_range.y > rough_range.x
        ? saturate((normal.w - rough_range.x) / (rough_range.y - rough_range.x)) : (normal.w >= rough_range.x ? 1.0 : 0.0);
    if (!(surface < 1.0)) {
        motion_out[id.xy] = primary;
        return;
    }
    distance = neighbourhood_distance(int2(id.xy), depth, normal.xyz, distance);
    float3 moved = reflected_object_motion(id.xy, depth, distance, normal.xyz);
    motion_out[id.xy] = lerp(virtual_motion(id.xy, depth, distance, primary, moved), primary, surface);
    return;
#endif
    motion_out[id.xy] = virtual_motion(id.xy, depth, distance, primary, 0.0);
}
"#;

struct Pipeline {
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
}

// SAFETY: the pipeline and root signature are immutable and can be used to record lists concurrently.
unsafe impl Send for Pipeline {}
// SAFETY: both objects are immutable after creation.
unsafe impl Sync for Pipeline {}

const WORDS: usize = 28;

/// The roughness range over which the virtual-point motion gives way to the surface motion.
/// RTXPT computes specular motion only below roughness 0.25 (`kSpecularRoughnessThreshold`,
/// `Rtxpt/Shaders/PathTracer/PathTracer.hlsli:24`; `Rtxpt/ProcessingPasses/DenoisingGuidesBaker.hlsl:517-553`).
/// `DARNER_DIAG_RR_SPECULAR_ROUGHNESS=<from>[,<to>]` sets the range in a diagnostics build.
fn rough_range() -> [f32; 2] {
    #[cfg(feature = "diagnostics")]
    {
        static RANGE: OnceLock<[f32; 2]> = OnceLock::new();
        *RANGE.get_or_init(|| {
            let value = std::env::var("DARNER_DIAG_RR_SPECULAR_ROUGHNESS").unwrap_or_default();
            let parsed: Vec<f32> = value.split(',').filter_map(|v| v.trim().parse().ok()).collect();
            match parsed[..] {
                [from] => [from, from],
                [from, to] if to >= from => [from, to],
                _ => [0.25, 0.25],
            }
        })
    }
    #[cfg(not(feature = "diagnostics"))]
    [0.25, 0.25]
}
/// [`WORDS`], then the world-to-view rows, the eye's step and whether reflected objects' motion is read.
const OBJECT_WORDS: usize = 44;
const DYNAMIC_WORDS: usize = 60;

fn constants(render: [u32; 2], current: &View, previous: &View, mvec_scale: [f32; 2]) -> Result<[u32; WORDS], String> {
    let matrix = current.clip_to_previous(previous);
    if render.contains(&0) || mvec_scale.iter().any(|v| !v.is_finite() || *v == 0.0)
        || current.scale.iter().any(|v| !v.is_finite() || *v <= 0.0)
        || current.jitter.iter().any(|v| !v.is_finite())
        || !current.projection[2][2].is_finite() || !current.projection[3][2].is_finite()
        || current.projection[3][2] == 0.0
        || matrix.iter().flatten().any(|v| !v.is_finite())
    {
        return Err("virtual reflection motion needs valid camera and motion scales".into());
    }
    let mut constants = [0; WORDS];
    constants[..2].copy_from_slice(&render);
    constants[2..4].copy_from_slice(&mvec_scale.map(f32::to_bits));
    constants[4..6].copy_from_slice(&current.jitter.map(f32::to_bits));
    constants[6] = current.projection[2][2].to_bits();
    constants[7] = current.projection[3][2].to_bits();
    constants[8..10].copy_from_slice(&current.scale.map(f32::to_bits));
    constants[10..12].copy_from_slice(&rough_range().map(f32::to_bits));
    for (out, value) in constants[12..].iter_mut().zip(matrix.into_iter().flatten()) {
        *out = value.to_bits();
    }
    Ok(constants)
}

/// The motion texture of [`record`], made again when the render size changes.
static TARGET: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);

/// Records a render-size motion texture from inputs already in shader-resource state, with the
/// converted normals and roughness (`normal_roughness`). `depth` is the reflecting surface's,
/// `scene_depth` the upscale's; `object` the reflected objects' transforms. The returned texture
/// is in [`convert::STATE`].
#[allow(clippy::too_many_arguments)]
pub(in crate::streamline) fn record(
    host: &HostList,
    render: [u32; 2],
    depth: &ID3D12Resource,
    scene_depth: &ID3D12Resource,
    motion: &ID3D12Resource,
    hit_distance: &ID3D12Resource,
    normal_roughness: &ID3D12Resource,
    current: &View,
    previous: &View,
    mvec_scale: [f32; 2],
    object: &super::object_motion::Pairs,
) -> Result<ID3D12Resource, String> {
    let mut words = [0; OBJECT_WORDS];
    words[..WORDS].copy_from_slice(&constants(render, current, previous, mvec_scale)?);
    for (out, value) in words[WORDS..].iter_mut().zip(current.world_to_view[..3].iter().flatten()) {
        *out = value.to_bits();
    }
    words[40..43].copy_from_slice(&object.eye_step.map(f32::to_bits));
    words[43] = object.texels;
    let scene = input_formats(render, scene_depth, motion, hit_distance)?[0];
    let device = &crate::host::host().ok_or("no host device")?.device;
    let inputs = input_formats(render, depth, motion, hit_distance)?;
    // SAFETY: the caller holds the converted normal texture.
    let normal = unsafe { normal_roughness.GetDesc() };
    if normal.Format != NORMAL_FORMAT || normal.Width != u64::from(render[0]) || normal.Height != render[1] {
        return Err("reflection motion needs render-size converted normals with roughness".into());
    }
    let output = {
        let mut target = TARGET.lock().unwrap_or_else(|e| e.into_inner());
        match target.as_ref() {
            Some((size, texture)) if *size == render => texture.clone(),
            _ => {
                let texture = convert::texture(device, render, FORMAT).map_err(|e| format!("virtual reflection motion texture: {e}"))?;
                *target = Some((render, texture.clone()));
                texture
            }
        }
    };
    record_pass(host, device, render, &[inputs[0], inputs[1], inputs[2], (normal_roughness, NORMAL_FORMAT), scene], &[&output], &words,
        Some([object.words, object.pairs]))?;
    Ok(output)
}

#[cfg(feature = "diagnostics")]
pub(in crate::streamline) struct History {
    depth: ID3D12Resource,
    normal_roughness: ID3D12Resource,
    motion: ID3D12Resource,
    source: ID3D12Resource,
    native_outputs: Option<[ID3D12Resource; 2]>,
    size: [u32; 2],
}

// SAFETY: recorded lists retain the resources. CPU callers share immutable snapshots.
#[cfg(feature = "diagnostics")]
unsafe impl Send for History {}
// SAFETY: lists pin each texture set until retirement. The pool lends only unreferenced sets.
#[cfg(feature = "diagnostics")]
unsafe impl Sync for History {}

/// Records motion, the current G-buffer snapshot, and a visible-secondary match mask.
#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
pub(in crate::streamline) fn record_dynamic(
    host: &HostList,
    render: [u32; 2],
    depth: &ID3D12Resource,
    motion: &ID3D12Resource,
    hit_distance: &ID3D12Resource,
    packed_normal: &ID3D12Resource,
    current: &View,
    previous: &View,
    previous_history: Option<&Arc<History>>,
    pool: &mut Vec<Arc<History>>,
    mvec_scale: [f32; 2],
    vectors_jittered: bool,
) -> Result<(ID3D12Resource, Arc<History>, ID3D12Resource), String> {
    if previous_history.is_some_and(|history| history.size != render) {
        return Err("dynamic reflection motion needs matching camera history".into());
    }
    let words = dynamic_constants(render, current, previous, mvec_scale, previous_history.is_some(), vectors_jittered)?;
    let inputs = input_formats(render, depth, motion, hit_distance)?;
    // SAFETY: the caller holds the converted normal texture.
    let normal = unsafe { packed_normal.GetDesc() };
    if normal.Format != NORMAL_FORMAT || normal.Width != u64::from(render[0]) || normal.Height != render[1]
        || normal.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || normal.DepthOrArraySize != 1
        || normal.SampleDesc.Count != 1
    {
        return Err("dynamic reflection motion needs render-size converted normals with roughness".into());
    }
    let device = &crate::host::host().ok_or("no host device")?.device;
    let texture = |format| convert::texture(device, render, format).map_err(|e| format!("dynamic reflection motion texture: {e}"));
    let history = {
        pool.retain(|entry| entry.size == render);
        if let Some(free) = pool.iter().find(|entry| Arc::strong_count(entry) == 1) {
            Arc::clone(free)
        } else {
            if pool.len() == 4 {
                return Err("all reflection history slots are in use".into());
            }
            let entry = Arc::new(History {
                size: render,
                depth: texture(DXGI_FORMAT_R32_FLOAT)?,
                normal_roughness: texture(NORMAL_FORMAT)?,
                motion: texture(FORMAT)?,
                source: texture(DXGI_FORMAT_R32_UINT)?,
                native_outputs: if super::native_history::enabled() {
                    Some([texture(FORMAT)?, texture(DXGI_FORMAT_R32_UINT)?])
                } else { None },
            });
            pool.push(Arc::clone(&entry));
            entry
        }
    };
    let (past_depth, past_normal) = previous_history
        .map_or((inputs[0], packed_normal), |past| ((&past.depth, DXGI_FORMAT_R32_FLOAT), &past.normal_roughness));
    record_pass(host, device, render,
        &[inputs[0], inputs[1], inputs[2], (packed_normal, NORMAL_FORMAT), past_depth, (past_normal, NORMAL_FORMAT)],
        &[&history.motion, &history.depth, &history.normal_roughness, &history.source], &words, None)?;
    host.hold(Box::new(Arc::clone(&history)));
    if let Some(past) = previous_history { host.hold(Box::new(Arc::clone(past))); }
    Ok((history.motion.clone(), Arc::clone(&history), history.source.clone()))
}

#[cfg(any(feature = "diagnostics", test))]
fn dynamic_constants(
    render: [u32; 2], current: &View, previous: &View, scale: [f32; 2], history: bool, vectors_jittered: bool,
) -> Result<[u32; DYNAMIC_WORDS], String> {
    let camera = constants(render, current, previous, scale)?;
    if previous.jitter.iter().any(|v| !v.is_finite())
        || previous.scale.iter().any(|v| !v.is_finite() || *v <= 0.0)
        || !previous.projection[2][2].is_finite()
        || !previous.projection[3][2].is_finite()
        || previous.projection[3][2] == 0.0
    {
        return Err("dynamic reflection motion needs valid camera history".into());
    }
    let mut words = [0; DYNAMIC_WORDS];
    words[..WORDS].copy_from_slice(&camera);
    words[28..30].copy_from_slice(&previous.jitter.map(f32::to_bits));
    words[30] = previous.projection[2][2].to_bits();
    words[31] = previous.projection[3][2].to_bits();
    words[32..34].copy_from_slice(&previous.scale.map(f32::to_bits));
    words[34] = u32::from(history);
    words[35] = u32::from(vectors_jittered);
    for (out, value) in words[36..].iter_mut().zip(
        current.world_to_view[..3].iter().chain(&previous.world_to_view[..3]).flatten()
    ) {
        *out = value.to_bits();
    }
    Ok(words)
}

fn input_formats<'a>(
    render: [u32; 2],
    depth: &'a ID3D12Resource,
    motion: &'a ID3D12Resource,
    hit_distance: &'a ID3D12Resource,
) -> Result<[(&'a ID3D12Resource, DXGI_FORMAT); 3], String> {
    let textures = [depth, motion, hit_distance];
    // SAFETY: the caller holds the input textures.
    let descriptions = textures.map(|texture| unsafe { texture.GetDesc() });
    if descriptions.iter().any(|d| d.Width < u64::from(render[0]) || d.Height < render[1]
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.DepthOrArraySize != 1 || d.SampleDesc.Count != 1)
    {
        return Err("reflection motion needs a render-size input region".into());
    }
    let [depth_format, motion_format, hit_format] = descriptions.map(|desc| desc.Format);
    let depth_format = match depth_format {
        DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => depth_format,
        _ => return Err("reflection motion needs a readable hardware depth texture".into()),
    };
    if !matches!(motion_format, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R32G32_FLOAT) || hit_format != DXGI_FORMAT_R32_FLOAT {
        return Err("reflection motion needs float motion and hit-distance textures".into());
    }
    Ok([(depth, depth_format), (motion, motion_format), (hit_distance, hit_format)])
}

fn record_pass(
    host: &HostList,
    device: &ID3D12Device,
    render: [u32; 2],
    inputs: &[(&ID3D12Resource, DXGI_FORMAT)],
    outputs: &[&ID3D12Resource],
    words: &[u32],
    object: Option<[u64; 2]>,
) -> Result<(), String> {
    let dynamic = words.len() == DYNAMIC_WORDS;
    static PIPELINES: [OnceLock<Result<Pipeline, String>>; 2] = [const { OnceLock::new() }; 2];
    let pipeline = PIPELINES[usize::from(dynamic)].get_or_init(|| Pipeline::new(device, dynamic)).as_ref().map_err(Clone::clone)?;
    let heap = encode(&host.list, device, pipeline, render, inputs, outputs, words, object)?;
    for (input, _) in inputs {
        host.keep(*input);
    }
    for output in outputs {
        host.keep(*output);
    }
    host.keep(&heap);
    Ok(())
}

impl Pipeline {
    fn new(device: &ID3D12Device, dynamic: bool) -> Result<Self, String> {
        let source = if dynamic { format!("#define DYNAMIC\n{SOURCE}") } else { SOURCE.to_owned() };
        let code = crate::hlsl::compile_for("Reflection motion", &source, "main", "cs_5_1")
            .map_err(|e| format!("reflection motion shader: {e}"))?;
        let bytes = code.as_slice();
        // SAFETY: bytes holds the compiled shader and its embedded root signature.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)
                .map_err(|e| format!("reflection motion root signature: {e}"))?;
            let state: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            }).map_err(|e| format!("reflection motion pipeline: {e}"))?;
            Ok(Self { root, state })
        }
    }
}

fn encode(
    list: &ID3D12GraphicsCommandList,
    device: &ID3D12Device,
    pipeline: &Pipeline,
    render: [u32; 2],
    inputs: &[(&ID3D12Resource, DXGI_FORMAT)],
    outputs: &[&ID3D12Resource],
    words: &[u32],
    object: Option<[u64; 2]>,
) -> Result<ID3D12DescriptorHeap, String> {
    // SAFETY: the open list reads prepared inputs. The caller keeps the textures and heap alive through execution.
    unsafe {
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: (inputs.len() + outputs.len()) as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        }).map_err(|e| format!("reflection motion descriptors: {e}"))?;
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let at = |i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step };
        for (i, &(texture, format)) in inputs.iter().enumerate() {
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1, ..Default::default()
                } },
            };
            device.CreateShaderResourceView(texture, Some(&srv), at(i));
        }
        let rest = D3D12_RESOURCE_STATES(convert::STATE as i32);
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        for (i, &texture) in outputs.iter().enumerate() {
            device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, at(inputs.len() + i));
            crate::barstat::rb(list, &[crate::host::transition(texture, rest, write)]);
        }
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&pipeline.root);
        list.SetPipelineState(&pipeline.state);
        list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        // (The hit words and the pairs of transforms: `object_motion.rs`.)
        for (i, at) in object.into_iter().flatten().enumerate() {
            list.SetComputeRootUnorderedAccessView(2 + i as u32, at);
        }
        list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        for &texture in outputs {
            crate::barstat::rb(list, &[crate::host::transition(texture, write, rest)]);
        }
        Ok(heap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indirect::tests::WarpHarness;
    use crate::streamline::plan::{IDENTITY, invert};

    #[test]
    fn follows_visible_secondary_motion_and_rejects_occlusion_on_warp() {
        let Some(mut gpu) = WarpHarness::new() else { return };
        let made = Pipeline::new(&gpu.device, true).unwrap();
        let render = [16, 4];
        let projection = [
            [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, -1.0], [0.0, 0.0, 1.0, 0.0],
        ];
        let view = View {
            world_to_view: IDENTITY, view_to_world: IDENTITY, position: [0.0; 3], scale: [1.0; 2],
            jitter: [0.0; 2], projection, inverse_projection: invert(&projection).unwrap(),
        };
        let formats = [DXGI_FORMAT_R32_FLOAT, FORMAT, DXGI_FORMAT_R32_FLOAT, NORMAL_FORMAT,
            DXGI_FORMAT_R32_FLOAT, NORMAL_FORMAT];
        let formats_out = [FORMAT, DXGI_FORMAT_R32_FLOAT, NORMAL_FORMAT, DXGI_FORMAT_R32_UINT];
        let outputs = formats_out.map(|format| convert::texture(&gpu.device, render, format).unwrap());
        let stride = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;
        let (readback, mapped, _) = gpu.shared_buffer(u64::from(render[1]) * 2 * stride);
        // SAFETY: the initialized textures, descriptors and pipeline stay alive until WARP finishes the list.
        unsafe {
            let textures = formats.map(|format| {
                let mut texture: Option<ID3D12Resource> = None;
                gpu.device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: u64::from(render[0]), Height: render[1],
                        DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut texture,
                ).unwrap();
                texture.unwrap()
            });
            let rtvs: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 6, ..Default::default()
            }).unwrap();
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let rtv = |i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtvs.GetCPUDescriptorHandleForHeapStart().ptr + i * step };
            for (i, texture) in textures.iter().enumerate() {
                gpu.device.CreateRenderTargetView(texture, None, rtv(i));
                let value = match i {
                    0 | 4 => [0.125; 4],
                    3 | 5 => [0.0, 0.0, 1.0, 1.0],
                    _ => [0.0; 4],
                };
                gpu.list.ClearRenderTargetView(rtv(i), &value, None);
            }
            let plane = windows::Win32::Foundation::RECT { left: 10, right: 11, top: 0, bottom: 4 };
            for i in [0, 4] {
                gpu.list.ClearRenderTargetView(rtv(i), &[0.25; 4], Some(&[plane]));
            }
            for i in [3, 5] {
                gpu.list.ClearRenderTargetView(rtv(i), &[-1.0, 0.0, 0.0, 0.0], Some(&[plane]));
            }
            for y in 0..render[1] as i32 {
                let y_pos = 4.0 * (2.0 * (y as f32 + 0.5) / render[1] as f32 - 1.0);
                let distance = (1.25f32.powi(2) + y_pos.powi(2) + 4.0f32.powi(2)).sqrt();
                let sample = windows::Win32::Foundation::RECT { top: y, bottom: y + 1, ..plane };
                let hit = windows::Win32::Foundation::RECT { left: 7, right: 9, ..sample };
                let motion = if y == 2 { -1.0 } else { -0.09375 };
                gpu.list.ClearRenderTargetView(rtv(2), &[distance; 4], Some(&[sample]));
                gpu.list.ClearRenderTargetView(rtv(1), &[motion, 0.0, 0.0, 0.0], Some(&[hit]));
            }
            let occluder = windows::Win32::Foundation::RECT { left: 5, right: 8, top: 0, bottom: 1 };
            gpu.list.ClearRenderTargetView(rtv(4), &[0.5; 4], Some(&[occluder]));
            let rough = windows::Win32::Foundation::RECT { top: 3, ..plane };
            gpu.list.ClearRenderTargetView(rtv(3), &[-1.0, 0.0, 0.0, 0.4], Some(&[rough]));
            gpu.list.ClearRenderTargetView(rtv(1), &[0.03125, 0.0, 0.0, 0.0], Some(&[rough]));
            let rest = D3D12_RESOURCE_STATES(convert::STATE as i32);
            for texture in &textures {
                crate::barstat::rb(&gpu.list, &[crate::host::transition(texture, D3D12_RESOURCE_STATE_RENDER_TARGET, rest)]);
            }
            let words = dynamic_constants(render, &view, &view, [1.0; 2], true, false).unwrap();
            let inputs = std::array::from_fn::<_, 6, _>(|i| (&textures[i], formats[i]));
            let outputs = outputs.each_ref();
            let _bindings = encode(&gpu.list, &gpu.device, &made, render, &inputs, &outputs, &words, None).unwrap();
            for (i, (texture, format)) in [(outputs[0], FORMAT), (outputs[3], DXGI_FORMAT_R32_UINT)].into_iter().enumerate() {
                crate::barstat::rb(&gpu.list, &[crate::host::transition(texture, rest, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                for y in 0..render[1] {
                    let dest = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&readback), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: (i as u64 * u64::from(render[1]) + u64::from(y)) * stride,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: 1, Height: 1, Depth: 1, RowPitch: 256 },
                        } },
                    };
                    let region = D3D12_BOX { left: 10, right: 11, top: y, bottom: y + 1, front: 0, back: 1 };
                    gpu.list.CopyTextureRegion(&dest, 0, 0, 0, &source, Some(&region));
                }
            }
            gpu.submit_and_wait();
            let masks = [4, 5, 6, 7].map(|i| mapped.add(i * stride as usize).cast::<u32>().read());
            assert_eq!(masks.map(|value| value == 1), [false, true, false, false]);
            let motions = [0, 1, 2, 3].map(|i| mapped.add(i * stride as usize).cast::<[f32; 2]>().read());
            for (&actual, expected) in motions.iter().flatten().zip([0.0, 0.0, 0.09375, 0.0, 0.0, 0.0, 0.03125, 0.0]) {
                assert!((actual - expected).abs() < 1e-5, "{motions:?}");
            }
        }
    }

    #[test]
    fn reprojects_static_virtual_points_and_preserves_primary_motion_on_warp() {
        let Some(mut gpu) = WarpHarness::new() else { return };
        let source = format!("{SOURCE}{}", r#"
RWByteAddressBuffer verified : register(u3);
[RootSignature("RootConstants(num32BitConstants=44, b0), UAV(u3)")]
[numthreads(6, 1, 1)]
void verify(uint3 id : SV_DispatchThreadID) {
    const float depths[6] = {0.5, 0.0, 0.5, asfloat(0x7fc00000), 0.5, 0.5};
    const float distances[6] = {4.0, 65504.0, 0.0, 4.0, asfloat(0x7fc00000), 4.0};
    // (The last one: a virtual point that was 0.6 to the right at the upscaling before.)
    float3 moved = id.x == 5 ? float3(0.6, 0.0, 0.0) : 0.0;
    float2 motion = virtual_motion(uint2(1, 0), depths[id.x], distances[id.x], float2(2.0, -3.0), moved);
    verified.Store2(id.x * 8, asuint(motion));
}
"#);
        crate::hlsl::compile_for("Virtual reflection motion", SOURCE, "main", "cs_5_1").unwrap();
        let code = crate::hlsl::compile_for("Virtual reflection motion test", &source, "verify", "cs_5_1").unwrap();
        let projection = [
            [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, -1.0], [0.0, 0.0, 1.0, 0.0],
        ];
        let view = View {
            world_to_view: IDENTITY, view_to_world: IDENTITY, position: [0.0; 3], scale: [1.0; 2],
            jitter: [0.0; 2], projection, inverse_projection: invert(&projection).unwrap(),
        };
        let shifted = View { position: [-1.0, -1.0, 0.0], ..view };
        let rotation = [
            [0.8, 0.0, 0.6, 0.0], [0.0, 1.0, 0.0, 0.0],
            [-0.6, 0.0, 0.8, 0.0], [0.0, 0.0, 0.0, 1.0],
        ];
        let panned = View { world_to_view: rotation, view_to_world: invert(&rotation).unwrap(), ..view };
        let behind = View { position: [0.0, 0.0, 10.0], ..view };
        let cases = [
            (view, view, [0.0; 2], [0.0; 2]),
            (View { jitter: [0.08, -0.12], ..view }, view, [0.0; 2], [0.0; 2]),
            (view, shifted, [-0.25, -1.0 / 12.0], [0.0; 2]),
            (view, panned, [1.125, 0.0], [1.125, 0.0]),
            (view, behind, [2.0, -3.0], [0.0; 2]),
        ];
        let stride = 6 * size_of::<[f32; 2]>();
        let bytes = (stride * cases.len()) as u64;
        let output = gpu.default_uav(bytes);
        let (readback, mapped, _) = gpu.shared_buffer(bytes);
        // SAFETY: the buffers and pipeline stay alive until the GPU harness waits for completion.
        unsafe {
            let root: ID3D12RootSignature = gpu.device.CreateRootSignature(0, &code).unwrap();
            let state: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            crate::barstat::rb(&gpu.list, &[crate::host::transition(&output, D3D12_RESOURCE_STATE_COMMON, write)]);
            gpu.list.SetComputeRootSignature(&root);
            gpu.list.SetPipelineState(&state);
            for (i, (current, previous, _, _)) in cases.iter().enumerate() {
                let mut words = [0; OBJECT_WORDS];
                words[..WORDS].copy_from_slice(&constants([3, 1], current, previous, [1.0 / 3.0, -1.0]).unwrap());
                gpu.list.SetComputeRoot32BitConstants(0, OBJECT_WORDS as u32, words.as_ptr().cast(), 0);
                gpu.list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress() + (i * stride) as u64);
                gpu.list.Dispatch(1, 1, 1);
            }
            crate::barstat::rb(&gpu.list, &[crate::host::transition(&output, write, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            gpu.list.CopyBufferRegion(&readback, 0, &output, 0, bytes);
            gpu.submit_and_wait();
            let actual = std::slice::from_raw_parts(mapped.cast::<[f32; 2]>(), cases.len() * 6);
            // (At rest the virtual point is 6 deep: 0.6 to the right is 0.1 of the half width, 0.15 texels of 3.)
            assert!((actual[5][0] - 0.15).abs() < 1e-5 && actual[5][1].abs() < 1e-5, "{:?}", actual[5]);
            for (row, (_, _, finite, infinity)) in actual.chunks_exact(6).zip(cases) {
                let expected = [finite, infinity, [2.0, -3.0], [2.0, -3.0], [2.0, -3.0]];
                for (value, wanted) in row.iter().flatten().zip(expected.into_iter().flatten()) {
                    assert!((*value - wanted).abs() < 1e-5, "{row:?} vs {expected:?}");
                }
            }
        }
        assert!(constants([3, 1], &view, &view, [0.0, 1.0]).is_err());
    }
}
