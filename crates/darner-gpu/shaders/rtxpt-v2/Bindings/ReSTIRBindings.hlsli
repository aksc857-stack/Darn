// D3D12 ReSTIR GI surface/radiance UAV bindings matching unmodified `RTXPT-v2/Rtxpt/Shaders/Bindings/ReSTIRBindings.hlsli`.
#ifndef __RESTIR_GI_BINDINGS_HLSLI__
#define __RESTIR_GI_BINDINGS_HLSLI__

#include "Bindings/BindingDataTypes.hlsli"
#include <donut/shaders/binding_helpers.hlsli>

RWTexture2D<float4> u_SecondarySurfacePositionNormal : register(u60);
RWTexture2D<float4> u_SecondarySurfaceRadiance       : register(u61);

void ReSTIRGI_StoreSecondarySurfacePositionAndNormal(uint2 pixPos, float3 worldPos, float3 normal)
{
    u_SecondarySurfacePositionNormal[pixPos] = float4(worldPos, asfloat(NDirToOctUnorm32(normal)));
}

void ReSTIRGI_StorePrimarySurfaceScatterPdf(uint2 pixPos, float scatterPdf)
{
    u_SecondarySurfaceRadiance[pixPos].a = scatterPdf;
}

void ReSTIRGI_AddSecondarySurfaceRadiance(uint2 pixPos, float3 secondaryRadiance)
{
    u_SecondarySurfaceRadiance[pixPos].rgb += secondaryRadiance;
}

void ReSTIRGI_Clear(uint2 pixPos)
{
    u_SecondarySurfaceRadiance[pixPos].rgba = float4(0, 0, 0, 0);
    ReSTIRGI_StoreSecondarySurfacePositionAndNormal(pixPos, float3(0, 0, 0), float3(0, 0, 0));
}

bool ReSTIRGI_IsEmpty(uint2 pixPos)
{
    return u_SecondarySurfaceRadiance[pixPos].a == 0;
}

// Pre-include our custom `StandardBSDF.hlsli` override (`DarnerFalcorBSDF`) BEFORE `Misc/GBufferHelpers.hlsli`
// so ReSTIR DI/GI/PT and NEE-AT/Reference share identical Marschner-Chiang Hair & Dual-Lobe Skin BSDFs.
#include "PathTracer/BSDFs/StandardBSDF.hlsli"

#endif // __RESTIR_GI_BINDINGS_HLSLI__
