// World-locked & exposure-independent SHaRC adapter for GTA VI's camera-relative `SceneBVH`.
//
// 1. World anchoring: `shadingData.posW` is camera-relative (`P_world - eye_world`), while
//    `sharcParameters.hashGridParameters.cameraPosition` carries `eye_world - sharc_origin`
//    (world eye relative to a fixed 256 m chunk anchor). Adding `cameraPosition` converts every
//    SHaRC deposit, query, and LOD evaluation into camera-translation-invariant `P_world - sharc_origin`
//    space while preserving exact camera distance (`cameraPosition - (posW + cameraPosition) == -posW`).
// 2. Exposure invariance: `g_Const.ptConsts.sharc.CameraPosition.w` carries `toCache = sharc_ref_pre_exp / pre_exp`
//    and `CameraPositionPrev.w` carries `fromCache = pre_exp / sharc_ref_pre_exp`. Converting all
//    deposited radiance (`directLighting`, `emissive`, `SharcUpdateMiss`) by `toCache` and queried
//    radiance by `fromCache` keeps the SHaRC hash table in constant reference exposure units so
//    GTA VI auto-exposure `pre_exp` changes never lag or create a positive-feedback brightening loop!

#ifndef __V2_SHARC_WORLD_ANCHOR_HLSLI__
#define __V2_SHARC_WORLD_ANCHOR_HLSLI__

#if RTXPT_SHARC_TRAIN || RTXPT_SHARC_CONSUME

inline float DarnerSharcToCacheScale()
{
    float s = g_Const.ptConsts.sharc.CameraPosition.w;
    return (isfinite(s) && s > 1e-4f) ? s : 1.0f;
}

inline float DarnerSharcFromCacheScale()
{
    float s = g_Const.ptConsts.sharc.CameraPositionPrev.w;
    return (isfinite(s) && s > 1e-4f) ? s : 1.0f;
}

inline uint DarnerHashGridGetLevel(float3 samplePosRel, HashGridParameters gridParams)
{
    return HashGridGetLevel(samplePosRel + gridParams.cameraPosition, gridParams);
}

inline bool DarnerSharcGetCachedRadiance(
    in SharcParameters sharcParameters,
    in SharcHitData sharcHitData,
    out float3 radiance,
    bool skipResponsiveLighting,
    bool blockQuery)
{
    // 1. Upstream `RTXPT-v2/Rtxpt/Shaders/PathTracer/PathTracerSHaRC.hlsli:284-287`: reject SHaRC
    //    queries on stable branches (`denoisingLayerOnBranch`) so primary/delta layers never
    //    discard cached radiance and terminate to black.
    // 2. BUG-44: Reject SHaRC queries on Vertex-2 glossy specular reflections (`vertexIndex == 2`
    //    and `!denoisingLayerBaseScatterDiff`), preventing 4.2 cm diffuse SHaRC voxels from
    //    smearing sharp high-contrast edges (e.g. white pillar + dark green baseboard reflected in
    //    varnished wood floors) into dull grey in NEE-AT!
    if (blockQuery)
    {
        radiance = float3(0.0f, 0.0f, 0.0f);
        return false;
    }
    // Never substitute a view-independent diffuse SHaRC voxel on the smooth Fresnel-dominated
    // analytic ocean water plane (`hitAnalyticWater`, roughness 0.055): doing so replaces grazing
    // sky/island reflections inside sliding glass doors with dark diffuse water albedo.
    // Animated wave normals (`RageEvalAnalyticWaterNormal`) tilt `normalWorld.z` to `~0.985..0.998`,
    // so test `normalWorld.z > 0.90f` rather than `> 0.999f`.
    if ((g_MiniConst.params2.z & 2052u) != 0u
        && abs(sharcHitData.positionWorld.z - asfloat(g_MiniConst.params3.x)) < 0.12f
        && sharcHitData.normalWorld.z > 0.90f)
    {
        radiance = float3(0.0f, 0.0f, 0.0f);
        return false;
    }
    float toCache = DarnerSharcToCacheScale();
    float fromCache = DarnerSharcFromCacheScale();
    SharcHitData hitAnchored = sharcHitData;
    hitAnchored.positionWorld += sharcParameters.hashGridParameters.cameraPosition;
#if SHARC_SEPARATE_EMISSIVE
    hitAnchored.emissive *= toCache;
#endif
    bool ok = SharcGetCachedRadiance(sharcParameters, hitAnchored, radiance, skipResponsiveLighting);
    if (ok)
    {
        radiance *= fromCache;
        // Never early-terminate `rtxpt_fill` to literal `[0,0,0]` from an under-trained SHaRC
        // voxel (e.g. frosted-window exterior bounces where sparse 6x6 training rays missed the
        // Sun): fall through cleanly to real Bounce-1+ NEE and Bounce 2-4!
        if (!any(radiance > 1e-5f))
            return false;
    }
    return ok;
}

inline bool DarnerSharcUpdateHit(
    in SharcParameters sharcParameters,
    inout SharcState sharcState,
    SharcHitData sharcHitData,
    float3 directLighting,
    float random)
{
    float toCache = DarnerSharcToCacheScale();
    SharcHitData hitAnchored = sharcHitData;
    hitAnchored.positionWorld += sharcParameters.hashGridParameters.cameraPosition;
#if SHARC_SEPARATE_EMISSIVE
    hitAnchored.emissive *= toCache;
#endif
    return SharcUpdateHit(sharcParameters, sharcState, hitAnchored, directLighting * toCache, random);
}

inline void DarnerSharcUpdateMiss(
    in SharcParameters sharcParameters,
    in SharcState sharcState,
    float3 radiance)
{
    SharcUpdateMiss(sharcParameters, sharcState, radiance * DarnerSharcToCacheScale());
}

#define HashGridGetLevel        DarnerHashGridGetLevel
#define SharcGetCachedRadiance(params, hitData, rad, skip) \
    DarnerSharcGetCachedRadiance((params), (hitData), (rad), (skip), \
        path.hasFlag(PathFlags::denoisingLayerOnBranch) \
        || (((path.flagsAndVertexIndex & kVertexIndexBitMask) == 2u) \
            && !path.hasFlag(PathFlags::denoisingLayerBaseScatterDiff) \
            && (g_Const.ptConsts.sharc.TerminateThreshold >= 2.5f)))
#define SharcUpdateHit          DarnerSharcUpdateHit
#define SharcUpdateMiss         DarnerSharcUpdateMiss

#endif // RTXPT_SHARC_TRAIN || RTXPT_SHARC_CONSUME

#endif // __V2_SHARC_WORLD_ANCHOR_HLSLI__
