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

// GTA VI per-light clip-plane, finite-range (`r_max`), barn-door, 2D/Cube Gobo, `+0x4C` textured
// area/emissive light, `r18` flags, and RT shadow owner-fixture descriptor (`240B`, `t33`, exact match
// to `abi.rs::RageLightClipData`).
struct RageLightClipData
{
    float4 clipPlanes[12];
    float4 lightPosInvRmaxSq; // xyz = unshifted camera-relative light center, w = 1 / r_max^2
    uint4  meta;              // x = clipCount(0..11) | (clipInvert<<4) | (areaMipCount<<8), y = kind==3 ? f16(fadeSlope)|(f16(fadeBias)<<16) : rBulbSq, z = kind | (r18_hi16<<16), w = barn/beam/cap | (f16(rectHairScale)<<16)
    float4 axisAHw;           // xyz = tangent_a, w = halfWidth
    float4 axisCHh;           // xyz = axis_c = cross(dir, tangent_a), w = halfHeight
    float4 barnDoors;         // [aScale, aBias, cScale, cBias]
    uint4  ownerKeysBias;     // [owner_key52, owner_key53, shadow_near_bias_bits, shadow_flags]
    float4 dirFade;           // xyz = normalized light dir, w = gobo_dist_fade_bias (`+0x64`)
    float4 goboProjUv;        // xy = Spot(goboProjXY,goboProjZ) / Rect(projMipScaleXY), zw = goboUvScale (`+0x70`)
    uint4  goboMeta;          // x = gobo_srv_idx (`+0x30[23:0]`), y = gobo_tint_rgb24 (`+0x40[23:0]`), z = f16(gobo_fade_slope) | (capBlend << 16), w = minRoughBoost | (f16(specEmitRadius) << 16)
    float4 motionMeta;        // xyz = delta_world_pos, w = is_moving (0/1)
    uint4  areaMeta;          // x = area_tex_srv_idx (`+0x4C[23:0]`) | (diff_blend<<24), y = rec[+0x74] uvScale f16x2, z = rec[+0x78] uvBias f16x2, w = rec[+0x50] projMipScale f16x2
};
StructuredBuffer<RageLightClipData> t_RageLightClips : register(t33);
// Retail Spot 2D Gobo sampler (`SQ_IMG_SAMP_WORD0 = 0x01B6`: Linear + CLAMP_TO_BORDER black (0,0,0,0)).
SamplerState s_LinearBorderBlackSampler : register(s5);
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
// GTA VI live half-res 2D raymarched volumetric aerial perspective transmittance (`577248728544d74b` `roots[1]+0x60`).
Texture2D<float4>               t_AerialTrans2D     : register(t42);

// GTA VI unified Stage-2 RT material resolve live GPU tables (`*scene` slots 81, 43, 80, 72, 45, 44, 38):
ByteAddressBuffer               t_RageMatHeap       : register(t49); // *scene+0x0A20: global GPU material/CBV heap (`R[+0x40/+0x60/+0x38]`)
ByteAddressBuffer               t_VehPaintMat       : register(t50); // *scene+0x0560: vehicle paint color/LUT/metal/rough/clearcoat table
ByteAddressBuffer               t_VehPaintFlags     : register(t51); // *scene+0x0A00: vehicle paint-slot flags/wear table
ByteAddressBuffer               t_VehInst           : register(t52); // *scene+0x0900: per-vehicle instance GPU data (overrides/livery/grad)
ByteAddressBuffer               t_VehDecal          : register(t53); // *scene+0x05A0: vehicle livery/decal UV/tint/SRV table
ByteAddressBuffer               t_EntityEmissive    : register(t54); // *scene+0x0580: per-entity live emissive intensity/color/override table
ByteAddressBuffer               t_PedTint2D         : register(t55); // *scene+0x04C0: 48B ped 2D tint palette row table (`invH`, `row0|1|2`)
// GTA VI live Far-World TLAS (`6d7fe7745ab9c6d8` view 0 / `scene0`, up to 10 km distant islands, bridges & skyline).
RaytracingAccelerationStructure FarSceneBVH         : register(t56);
// GTA VI live half-res 2D raymarched underwater volumetric transmittance (`cad2edef5ecea3ba` `roots[1]+24*4`, `t426`).
Texture2D<float4>               t_WaterTrans2D      : register(t57);
// GTA VI live G-buffer stencil plane (`*scene + 0x06C0`, bit 3 `0x08` = interior) & full-res interior mask (`*scene + 0x1400`, `d45b2b89:0001e0..0012f8`).
Texture2D<uint2>                t_RageStencil          : register(t58);
Texture2D<float4>               t_RageInteriorMask     : register(t59);
// GTA VI live Hair Dual-Scattering LUTs (`a944b2f732760372` / `e5a6ec7657990b89`):
// t60 = LUT1 256x2 Fresnel/L_path, t61 = LUT3 256x32x8 DualScale, t62 = LUT4 32x32x32 LongM, t63 = LUT5 32x64x32 AzimN.
Texture2D<float4>               t_HairLut1_FresnelPath : register(t60);
Texture3D<float>                t_HairLut3_DualScale   : register(t61);
Texture3D<float4>               t_HairLut4_LongM       : register(t62);
Texture3D<float4>               t_HairLut5_AzimN       : register(t63);
// GTA VI live Frame-N GPU `g_LuxCompressionInfo` (`*scene + 4*32`, dword 0 = `inv_pre_exp`):
// gives `V2Stage3OpaqueOutCS` 0-frame GPU lockstep with native auto-exposure & tonemap!
ByteAddressBuffer               t_LiveInvPreExp        : register(t64);
// O(1) GPU emissive-mesh `(instanceIndex << 10) | (geometryIndex & 0x3FF)` -> `neeTriangleLightIndex`
// hash table (`2048 x 16B = 32 KiB`, populated by `V2EmissiveExtract.hlsl` for exact BSDF-vs-NEE MIS).
struct EmissiveGeomHashEntry
{
    uint instAndGeom;
    uint baseLightIndex;
    uint triCount;
    uint stableGeomHash;
};
StructuredBuffer<EmissiveGeomHashEntry> t_EmissiveGeomHash : register(t65);
// 100% GPU-built Frame-N compacted local light lists (`V2BuildLocalLights.hlsl`):
// [0] = asfloat(uint4(glassCount, waterCount, distCount, movingCount)),
// [1..513) = active 512B positions, [513..1025) = glass (128x4), [1025..1409) = water (128x3), [1409..1601) = distant (64x3).
StructuredBuffer<float4>                t_LiveReflLights   : register(t66);
// GTA VI live Screen-Space Bent Cones (`*scene + 0x10C0`, `fd6bee808eca9976`, RGB = B_world*0.5+0.5):
// exact retail `1cd9bc63`/`d45b2b89` cone-cone micro-crevice & POM specular/cavity occlusion!
Texture2D<float4>                       t_RageBentCones    : register(t67);

// Optional 1-pixel forensic readback probe (256 bytes = 64 floats/uints; u60/u61 reserved for ReSTIR GI),
// plus native water reflection outputs (`u63` = RAGE `441c0b3940ddfa2d` RGB9E5 output, `u64` = DLSS-RR hitT).
RWByteAddressBuffer             u_ProbeBuffer       : register(u62);
RWTexture2D<uint>               u_WaterReflRgb9e5   : register(u63);
RWTexture2D<float>              u_WaterHitTOut      : register(u64);
RWTexture2D<float4>             u_NativeHdrSync     : register(u65);
RWTexture2D<float>              u_GlassDepthHistOut : register(u66);
// DLSS Ray Reconstruction Screen-Space Subsurface Scattering Guide (`R16_FLOAT` luminance delta, `u74`).
RWTexture2D<float>              u_RRSssGuide        : register(u74);

#endif // __SCENE_BINDINGS_HLSLI__
