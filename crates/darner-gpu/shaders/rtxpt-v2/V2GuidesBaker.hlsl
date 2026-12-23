// 6-line wrapper: activates our clean D3D12 bridge guards before unmodified `RTXPT-v2/Rtxpt/ProcessingPasses/DenoisingGuidesBaker.hlsl`.
#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "ProcessingPasses/DenoisingGuidesBaker.hlsl"
