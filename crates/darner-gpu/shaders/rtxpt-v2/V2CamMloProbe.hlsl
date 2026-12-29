// RTXPT v2 1-Thread Per-Frame Camera Sealed-MLO Canopy Probe (`V2CamMloProbe.hlsl`).
// Dispatched ONCE right before `BuildLayers`/`PathTracerFill` (`Dispatch(1,1,1)` = ~2 us),
// writing `u_ProbeBuffer[252]` = 0 or 1 and stripping the 7-offset camera canopy loop completely
// out of `fill_rgs`, `fill_chs`, and `V2GlassRefl.hlsl`.

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMloProbeCommon.hlsli"

[numthreads(1, 1, 1)]
void V2CamMloProbeCS(uint3 dtid : SV_DispatchThreadID)
{
    // BUG-46: Use GTA VI's exact `CPortalTracker` ground truth (`roomIdx > 0 && CInteriorInst != NULL`)
    // when available (bit 25 = valid, bit 26 = in MLO room; 0 BVH rays, 0% false positives under
    // outdoor overhangs & stilt decks!), falling back to `CamIsInSealedMloRoom()` otherwise.
    bool inMlo = ((g_MiniConst.params2.z & 33554432u) != 0u)
        ? ((g_MiniConst.params2.z & 67108864u) != 0u)
        : CamIsInSealedMloRoom();
    u_ProbeBuffer.Store(252u, inMlo ? 1u : 0u);
}
