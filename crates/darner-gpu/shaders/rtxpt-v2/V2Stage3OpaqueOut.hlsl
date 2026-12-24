// RTXPT v2 Arch 2A Stage-3 Opaque Output Injection (`V2Stage3OpaqueOut.hlsl`).
// Runs directly at Stage 3 (replacing GTA VI's ~480 `TL_PS_PBR_MATERIAL_*` deferred opaque
// lighting draws) right after `PrepareDLSSRRGuides` + `V2SkinSssCS`.
//
// Contract with GTA VI Stages 4-9 (100% native sky, 4K volumetric clouds, aerial perspective
// `57724872`, 12-pass water transmission/SSS/caustics `cad2edef5ecea3ba`, forward glass +
// smudges + alpha particles + emissive hazes, and native `00fae014` auto-exposure):
//   - Sky (`hwDepth == 0`): return untouched so GTA VI renders native sky + 4K clouds.
//   - Near opaque (`hwDepth > 0 && ptDepth > 0`): write `float4(u_OutputColor.rgb, albedoFreeLum)`
//     into `u_NativeHdrSync` (`primary_color`), matching retail `TL_PS_PBR_MATERIAL_*` RGBA16F.
//   - Distant opaque beyond ~220 m Near TLAS (`hwDepth > 0 && ptDepth == 0`, e.g. far islands,
//     bridges, skyline, blimp): shade UN-FOGGED direct sun + live cloud shadow + live HDR sky
//     IBL + emissive (NO `t_AerialTrans2D` here — Stage 4+ `57724872` applies exact volumetric
//     aerial perspective natively onto `primary_color`!), populate fallback DLSS-RR guides, and
//     write `float4(surfLit, albedoFreeLum)` into `u_NativeHdrSync` (`primary_color`).

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

inline bool Stage3ReconstructPosW(uint2 px, float depthVal, out float3 outPosW, out float outDist)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDist = 0.0f;
    if (!(depthVal > 0.0f) || !isfinite(depthVal))
        return false;
    float2 jit = g_Const.ptConsts.camera.Jitter;
    float2 uv = (float2(px) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, depthVal, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    outDist = length(outPosW - g_Const.ptConsts.camera.PosW);
    return all(isfinite(outPosW)) && isfinite(outDist) && outDist > 1e-3f;
}

groupshared float gs_Stage3LumSum[64];
groupshared float gs_Stage3LumCnt[64];

[numthreads(8, 8, 1)]
void V2Stage3OpaqueOutCS(
    uint3 dispatchThreadID : SV_DispatchThreadID,
    uint  groupIndex       : SV_GroupIndex)
{
    uint2 px = dispatchThreadID.xy;
    bool inBounds = (px.x < g_Const.ptConsts.imageWidth && px.y < g_Const.ptConsts.imageHeight);
    float hwDepth = inBounds ? abs(t_RageDepth[px]) : 0.0f;
    bool validOpaque = inBounds && isfinite(hwDepth) && (hwDepth > 0.0f);

    float3 outCol = float3(0.0f, 0.0f, 0.0f);
    float3 dAlb = float3(0.5f, 0.5f, 0.5f);
    float3 sAlb = float3(0.04f, 0.04f, 0.04f);

    if (validOpaque)
    {
    float ptDepth = u_Depth[px];
    uint flags = g_MiniConst.params2.z;
    bool matAuditHeatmap = (flags & 64u) != 0u;
    float clampLimit = g_Const.ptConsts.DLSSRRBrightnessClampK;

    if (ptDepth > 0.0f)
    {
        outCol = u_OutputColor[px].rgb;
        if (!all(isfinite(outCol)))
            outCol = float3(0.0f, 0.0f, 0.0f);
        outCol = clamp(outCol, 0.0f.xxx, clampLimit.xxx);
        dAlb = max(u_RRDiffuseAlbedo[px].rgb, 0.0f.xxx);
        sAlb = max(u_RRSpecAlbedo[px].rgb, 0.0f.xxx);
        uint opMatId = ((uint)round(saturate(t_RageAlbedo[px].a) * 255.0f)) & 31u;
        // Match Stock `dlss/rr/convert.rs` & `a944b2f7:@000CB0..@000FD0` on `matId == 6` hair:
        // 1. Zero sky-miss `hitT = 65504` and bind real skinned hair motion vectors to `u_RRSpecMotionVectors`.
        // 2. Modulate `u_RRSpecAlbedo` & `u_RRDiffuseAlbedo` by exact `a944b2f7` `hairSpecAO` / `hairDiffAO`
        //    (`sqrt(hairAO * ssHairVis)`, 5.67x ridge-vs-groove!) so DLSS-RR demodulates the smooth indoor
        //    lighting field cleanly and preserves razor-sharp 4K vertical hair strands instead of blurring flat!
        if (opMatId == 6u)
        {
            u_SpecularHitT[px] = 0.0f;
            u_RRSpecMotionVectors[px] = u_MotionVectors[px].xy;
            uint g8 = (uint)round(saturate(t_RageExtra4[px].g) * 255.0f);
            float hairAO = (float)(g8 & 15u) * (1.0f / 15.0f);
            float ssVis = RageEvalSsHairVis(px);
            float s = sqrt(saturate(hairAO * ssVis));
            float rawR = clamp(1.0f - saturate(t_RageNormals[px].r), 0.045f, 1.0f);
            float aRaw = max(0.001f, rawR * rawR);
            float specRoughM = lerp(0.65f * aRaw + 0.55f, 0.16f * aRaw + 1.4f, aRaw);
            float specAO = (1.40f * s + 0.30f) * specRoughM;
            float diffAO = 0.91f * s + 0.195f;
            dAlb = saturate(dAlb * diffAO);
            sAlb = saturate(sAlb * specAO);
            u_RRDiffuseAlbedo[px] = float4(dAlb, 1.0f);
            u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
        }
        else
        {
            // Preserve glossy coat roughness & specular albedo for DLSS-RR on outdoor standing
            // rainwater puddles (`WETCOAT`, `GBuffer5.a < 1`) and car paint (`CLEARCOAT`, `matId 1/13..17`)
            // so DLSS-RR computes real virtual Specular Motion Vectors instead of smearing wet streets/cars!
            float4 curNR = u_RRNormalsAndRoughness[px];
            float coatRoughOut = curNR.w;
            float coatF0Add = 0.0f;
            float coatWOut = 0.0f;
            bool isClearcoatMat = (opMatId == 1u || (opMatId >= 13u && opMatId <= 17u));
            if (isClearcoatMat)
            {
                uint g2a = (uint)round(saturate(t_RageSpecular[px].a) * 255.0f);
                bool packed44 = (opMatId == 15u || opMatId == 16u);
                float4 e3 = t_RageExtra3[px];
                float4 e4 = t_RageExtra4[px];
                float rawCoat = packed44 ? ((float)(g2a & 0x0Fu) * (1.0f / 15.0f)) : ((float)(g2a & 0x7Fu) * (1.0f / 127.0f));
                float cw = saturate(rawCoat * (1.0f - saturate(e3.y)));
                if (cw > 0.02f)
                {
                    float cr = packed44
                        ? ((float)((g2a >> 4u) & 0x0Fu) * (1.0f / 15.0f))
                        : ((opMatId == 1u) ? saturate(e4.r) : ((opMatId == 14u) ? saturate(e4.a) : saturate(e4.g)));
                    bool highIor = (opMatId == 15u || opMatId == 16u) && (((uint)round(saturate(e4.g) * 255.0f) & 128u) != 0u);
                    coatWOut = cw;
                    coatRoughOut = lerp(curNR.w, min(curNR.w, max(cr, 0.04f)), cw);
                    coatF0Add = (highIor ? 0.08f : 0.04f) * cw;
                }
            }
            else
            {
                float4 g5 = t_RageWetness[px];
                float wetCoat = saturate((1.0f - g5.a) * (255.0f / 128.5f));
                if (wetCoat > 0.02f)
                {
                    float3 nWet = any(g5.rgb > 1e-4f) ? RageDecodeOct24(g5.rgb) : curNR.xyz;
                    float puddle = smoothstep(0.99f, 1.0f, pow(saturate(nWet.z), 10.0f) * wetCoat);
                    float rWet = clamp(lerp(curNR.w, 0.14f * (1.0f - puddle), wetCoat * wetCoat), 0.045f, 1.0f);
                    coatWOut = wetCoat;
                    coatRoughOut = lerp(curNR.w, min(curNR.w, rWet), wetCoat);
                    coatF0Add = 0.025f * wetCoat;
                }
            }
            if (coatWOut > 0.02f)
            {
                u_RRNormalsAndRoughness[px] = float4(curNR.xyz, coatRoughOut);
                sAlb = saturate(max(sAlb, sAlb * (1.0f - coatF0Add) + coatF0Add.xxx));
                u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
            }
        }
        if (matAuditHeatmap)
        {
            uint matFlags = RageDecodeMatFlags(opMatId);
            uint cov = RageMatCoverageStatus(opMatId, matFlags);
            float3 tint = (cov == 2u) ? float3(1.0f, 0.05f, 0.90f)
                        : ((cov == 1u) ? float3(0.95f, 0.85f, 0.10f) : float3(0.10f, 0.75f, 0.20f));
            float lum = max(dot(outCol, float3(0.2126f, 0.7152f, 0.0722f)), 0.05f);
            outCol = lerp(outCol * 0.35f, tint * clamp(lum * 1.4f, 0.4f, 2.5f), 0.68f);
        }
    }
    else
    {
        // Distant opaque surface beyond ~220 m Near TLAS (`hwDepth > 0 && ptDepth == 0`):
        // shade un-fogged direct sun + cloud shadow + sky IBL + emissive; GTA VI Stage 4+
        // (`57724872`) applies exact live volumetric aerial perspective onto `primary_color`!
        Ray camRay = Bridge::computeCameraRay(px);
        float4 extra3 = t_RageExtra3[px];
        RageDecodedMaterial mat = RageDecodeGBufferMaterial(
            t_RageAlbedo[px],
            t_RageNormals[px],
            t_RageSpecular[px],
            extra3,
            t_RageExtra4[px],
            -camRay.dir,
            t_RageWetness[px]);
        dAlb = max(mat.diffuse * (1.0f - mat.metallic), 0.0001f.xxx);
        sAlb = lerp(mat.specularF0, mat.diffuse, mat.metallic);

        float3 distPosW = float3(0.0f, 0.0f, 0.0f);
        float distLen = 0.0f;
        bool hasPos = Stage3ReconstructPosW(px, hwDepth, distPosW, distLen);
        float3 N = mat.normalW;
        float3 V = -camRay.dir;
        float3 sunDir = t_CloudShadowParams[4].xyz;
        float3 sunIrr = t_CloudShadowParams[5].xyz;
        float sunLen2 = dot(sunDir, sunDir);
        bool isDistVeg = (mat.matId == 2u || mat.matId == 5u || mat.matId == 27u);
        float canopyAo = isDistVeg ? 0.22f : 0.65f;

        float3 direct = float3(0.0f, 0.0f, 0.0f);
        if (hasPos && sunLen2 > 0.25f && any(sunIrr > 0.0f))
        {
            sunDir *= rsqrt(sunLen2);
            float nDotL = saturate(dot(N, sunDir));
            if (nDotL > 0.0f)
            {
                float cs = RageEvalCloudShadow(distPosW);
                float lowSun = smoothstep(0.35f, 0.05f, sunDir.z);
                float backlit = saturate(dot(camRay.dir, sunDir));
                float backlitOcc = lerp(1.0f, 0.08f, backlit * lowSun);
                float distantSelfOcc = backlitOcc * canopyAo * lerp(0.55f, 1.0f, saturate(0.5f + 0.5f * N.z));
                float3 diffTerm = dAlb * 0.318309886f;
                float3 H = normalize(sunDir + V);
                float nDotH = saturate(dot(N, H));
                float a = max(mat.roughness * mat.roughness, 0.04f);
                float a2 = a * a;
                float denom = nDotH * nDotH * (a2 - 1.0f) + 1.0f;
                float D = a2 / max(3.14159265f * denom * denom, 1e-5f);
                float3 specTerm = sAlb * (D * 0.25f);
                direct = (diffTerm + specTerm) * sunIrr * (nDotL * cs * distantSelfOcc);
            }
        }
        float3 skyDiff = float3(0.0f, 0.0f, 0.0f);
        float3 skySpec = float3(0.0f, 0.0f, 0.0f);
        if (Bridge::HasEnvMap())
        {
            EnvMap env = Bridge::CreateEnvMap();
            float3 hemiDir = normalize(float3(N.xy * 0.65f, max(N.z, 0.15f)));
            float hemiVis = saturate(0.5f + 0.5f * N.z);
            skyDiff = env.Eval(hemiDir, 3.0f) * dAlb * (0.28f * canopyAo * hemiVis);
            float3 reflDir = reflect(camRay.dir, N);
            if (reflDir.z < 0.02f)
                reflDir = normalize(float3(reflDir.xy, 0.02f));
            skySpec = env.Eval(reflDir, clamp(mat.roughness * 4.0f, 0.5f, 4.0f)) * sAlb * saturate(1.0f - mat.roughness);
        }
        outCol = direct + skyDiff + skySpec + mat.emissive;
        if (!all(isfinite(outCol)))
            outCol = float3(0.0f, 0.0f, 0.0f);
        outCol = clamp(outCol, 0.0f.xxx, clampLimit.xxx);

        // Populate DLSS-RR guides for distant opaque pixels so Stage 9 Finalize leaves them ready.
        u_OutputColor[px] = float4(outCol, 1.0f);
        u_Depth[px] = hwDepth;
        u_RRDiffuseAlbedo[px] = float4(dAlb, 1.0f);
        u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
        u_RRNormalsAndRoughness[px] = float4(mat.normalW, mat.roughness);
        u_RRSpecMotionVectors[px] = Bridge::computeMotionVector(distPosW, distPosW).xy;
        u_SpecularHitT[px] = 0.0f;
        u_RRSssGuide[px] = 0.0f;
    }
    }

    // Retail `TL_PS_PBR_MATERIAL_*` writes pre-exposed HDR radiance in `.rgb` and albedo-free
    // luminance in `.a` so GTA VI's native `ComputeSceneHistogramCS` + `00fae014` auto-exposure
    // meters exact scene irradiance across Stages 3-9!
    // Average `albedoFreeLum` across the 8x8 threadgroup tile (unbiased mean of all opaque pixels)
    // so 25%-50% subsampling holes (`Balanced`/`UltraPerf`) and 1-spp dark-hair Monte Carlo zeros
    // never flood Histogram Bin 0 (`0.0f`) and trigger +5x auto-exposure surges during camera motion!
    float albedoFreeLum = 0.0f;
    if (validOpaque)
    {
        float rgbLum = dot(outCol, float3(0.2125f, 0.7154f, 0.0721f));
        // Match retail `TL_PS_PBR_MATERIAL_*` irradiance metering across BOTH dark outdoor asphalt /
        // foliage (`effAlb ~ 0.06..0.12`, needing 6-8x demodulation to avoid daylight overexposure)
        // and indoor motel walls/floors (`effAlb ~ 0.14..0.50`, avoiding >8x pitch-wall spikes).
        float effAlb = clamp(dot(dAlb + sAlb, float3(0.2125f, 0.7154f, 0.0721f)), 0.09f, 1.0f);
        albedoFreeLum = (rgbLum > 1e-5f)
            ? lerp(rgbLum, clamp(rgbLum * (0.78f / effAlb), rgbLum, min(rgbLum * 8.0f, 65000.0f)), 0.80f)
            : 0.0f;
    }
    gs_Stage3LumSum[groupIndex] = validOpaque ? clamp(albedoFreeLum, 0.0f, 65000.0f) : 0.0f;
    gs_Stage3LumCnt[groupIndex] = validOpaque ? 1.0f : 0.0f;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint stride = 32u; stride > 0u; stride >>= 1u)
    {
        if (groupIndex < stride)
        {
            gs_Stage3LumSum[groupIndex] += gs_Stage3LumSum[groupIndex + stride];
            gs_Stage3LumCnt[groupIndex] += gs_Stage3LumCnt[groupIndex + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (validOpaque)
    {
        float tileLum = (gs_Stage3LumCnt[0] > 0.0f)
            ? (gs_Stage3LumSum[0] / gs_Stage3LumCnt[0])
            : albedoFreeLum;
        u_NativeHdrSync[px] = float4(outCol, clamp(tileLum, 0.0f, 65000.0f));
    }
}
