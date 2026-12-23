// Minimal D3D12 scene bindings for RTXPT v2 (overrides RTXPT-v2/Rtxpt/Shaders/Bindings/SceneBindings.hlsli).
#ifndef __SCENE_BINDINGS_HLSLI__
#define __SCENE_BINDINGS_HLSLI__

RaytracingAccelerationStructure SceneBVH            : register(t0);
ByteAddressBuffer               t_RageRouting       : register(t1);
ByteAddressBuffer               t_RageInstances     : register(t2);
ByteAddressBuffer               t_RageAttributes    : register(t3);
ByteAddressBuffer               t_ViewShifts        : register(t4);
ByteAddressBuffer               t_RtPositionsPool   : register(t5);
ByteAddressBuffer               t_RageShadowCards   : register(t6);
ByteAddressBuffer               t_RtInstanceOffsets : register(t7);

// Per-route-index PBR material sidecar populated by `0x4EE0570` / `0x006A87C0` (`material_sidecar.rs`, 32B).
struct RageMaterialSidecar
{
    uint bumpSrv;          // BumpTex bindless SRV slot (`g_bvhShaderTable + 0x09`)
    uint specSrv;          // SpecularTex PRM bindless SRV slot (`+0x0A`: R=metal, G=rough, B=AO)
    uint emissiveSrv;      // Emissive bindless SRV slot (`+0x0B`)
    uint spec2Srv;         // SpecularTex2 (`+0x0E`) or RGB10 live CBV tint when `pbrPacked0 & 128`
    uint tintSrv;          // 2D TintPaletteTex SRV (`+0x2D`) or StudioPed byte offset when `pbrPacked0 & 32`
    uint shaderTypeFlags;  // [0..15] shader_type_id, [16..17] schema_kind, bit18=alphaGlass, bit19=diffIsNonAlbedo
    uint pbrPacked0;       // bit0=valid,1=bump,2=spec,3=emissive,4=ped2dTint,5=studioPed,6=pedEntity,7=cbvTint
    uint diffuseSrvCheck;  // exact `out_rec + 0x34` diffuse SRV slot for lockstep check
};
StructuredBuffer<RageMaterialSidecar> t_RageMaterialSidecar : register(t8);
ByteAddressBuffer                     t_StudioPedMat        : register(t9);

// GTA VI Primary Raster G-Buffer (`t20` stays bound in all passes; `t21..t27` are omitted during
// RTXDI passes which bind `t21..t26` for RTXDI reservoir/presampling buffers).
Texture2D<float4>               t_RageAlbedo        : register(t20);
#if !DARNER_RTXDI_PASS
Texture2D<float4>               t_RageNormals       : register(t21);
Texture2D<float4>               t_RageSpecular      : register(t22);
Texture2D<float>                t_RageDepth         : register(t23);
Texture2D<float2>               t_RageMotion        : register(t24);
Texture2D<float4>               t_RageExtra3        : register(t25);
Texture2D<float4>               t_RageExtra4        : register(t26);
Texture2D<float4>               t_TitleExposure     : register(t27);
#else
Texture2D<float4>               t_RageNormals       : register(t43);
Texture2D<float4>               t_RageSpecular      : register(t44);
Texture2D<float>                t_RageDepth         : register(t45);
Texture2D<float2>               t_RageMotion        : register(t46);
Texture2D<float4>               t_RageExtra3        : register(t47);
Texture2D<float4>               t_RageExtra4        : register(t48);
#endif
Texture2D<float4>               t_RageStockColor    : register(t28);
Texture2D<float4>               t_CloudShadowMap    : register(t29);
StructuredBuffer<float4>        t_CloudShadowParams : register(t30);
Texture2D<float4>               t_RageWater         : register(t31);
Texture2D<float>                t_RageWaterDepth    : register(t32);

// GTA VI per-light clip-plane, finite-range (`r_max`), barn-door, and RT shadow owner-fixture descriptor (`160B`, `t33`).
struct RageLightClipData
{
    float4 clipPlanes[4];
    float4 lightPosInvRmaxSq; // xyz = unshifted camera-relative light center, w = 1 / r_max^2
    uint4  meta;              // x = clipCount (0..4), y = clipInvert (0/1), z = kind, w = hasBarnDoors (0/1)
    float4 axisAHw;           // xyz = rect tangent_a, w = halfWidth
    float4 axisCHh;           // xyz = rect axis_c = cross(dir, tangent_a), w = halfHeight
    float4 barnDoors;         // [aScale, aBias, cScale, cBias]
    uint4  ownerKeysBias;     // [owner_key52, owner_key53, shadow_near_bias_bits, shadow_flags]
};
StructuredBuffer<RageLightClipData> t_RageLightClips : register(t33);
Texture2D<float>                t_WaterHitT         : register(t34);
// GTA VI native forward transparent glass geometry (`R32G32_UINT`: Oct24 normal + roughness + reverse-Z depth),
// dual-source Beer-Lambert spectral transmittance (`mrt1.rgb`), and unbaked glass smudges (`DLSS.TransparencyLayer`).
Texture2D<uint2>                t_RageGlassLayer    : register(t35);
Texture2D<float4>               t_RageGlassTrans    : register(t36);
Texture2D<float4>               t_RageGlassSmudge   : register(t37);
// GTA VI GBuffer5 wetness & standing-puddle coat (`+0x0DA0`, `05a8a301c0003780.pixel.asm`):
// rgb = Oct24 wet/puddle normal `N_wet`, a = `1.0` dry / `< 1.0` wet coat & standing rainwater puddles.
Texture2D<float4>               t_RageWetness       : register(t38);
// GTA VI live 1D vertex-color tint indirection tables (`3592426e3e9142d8`, `*scene + 36*32` / `+29*32`)
// and live 48-byte Skin SSS profile table (`1250dc0656b3c091`, `*scene + 20*32`).
ByteAddressBuffer               t_EntityTintTable   : register(t39); // 48B stride: u16 tintSlot at +0
ByteAddressBuffer               t_TintRowTable      : register(t40); // 8B stride: float liveRow at +0
ByteAddressBuffer               t_RageSssProfiles   : register(t41); // 48B stride: invD_mm, worldRadius_mm, flags

// GTA VI unified Stage-2 RT material resolve live GPU tables (`*scene` slots 81, 43, 80, 72, 45, 44, 38):
ByteAddressBuffer               t_RageMatHeap       : register(t49); // *scene+0x0A20: global GPU material/CBV heap (`R[+0x40/+0x60/+0x38]`)
ByteAddressBuffer               t_VehPaintMat       : register(t50); // *scene+0x0560: vehicle paint color/LUT/metal/rough/clearcoat table
ByteAddressBuffer               t_VehPaintFlags     : register(t51); // *scene+0x0A00: vehicle paint-slot flags/wear table
ByteAddressBuffer               t_VehInst           : register(t52); // *scene+0x0900: per-vehicle instance GPU data (overrides/livery/grad)
ByteAddressBuffer               t_VehDecal          : register(t53); // *scene+0x05A0: vehicle livery/decal UV/tint/SRV table
ByteAddressBuffer               t_EntityEmissive    : register(t54); // *scene+0x0580: per-entity live emissive intensity/color/override table
ByteAddressBuffer               t_PedTint2D         : register(t55); // *scene+0x04C0: 48B ped 2D tint palette row table (`invH`, `row0|1|2`)

// Optional 1-pixel forensic readback probe (256 bytes = 64 floats/uints; u60/u61 reserved for ReSTIR GI),
// plus native water reflection outputs (`u63` = RAGE `441c0b3940ddfa2d` RGB9E5 output, `u64` = DLSS-RR hitT).
RWByteAddressBuffer             u_ProbeBuffer       : register(u62);
RWTexture2D<uint>               u_WaterReflRgb9e5   : register(u63);
RWTexture2D<float>              u_WaterHitTOut      : register(u64);
RWTexture2D<float4>             u_NativeHdrSync     : register(u65);
// DLSS Ray Reconstruction Screen-Space Subsurface Scattering Guide (`R16_FLOAT` luminance delta, `u74`).
RWTexture2D<float>              u_RRSssGuide        : register(u74);

#endif // __SCENE_BINDINGS_HLSLI__
