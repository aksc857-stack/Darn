// Minimal wrapper activating our D3D12 bridge guards before unmodified `RTXPT-v2/Rtxpt/ProcessingPasses/SubSamplingCompaction.hlsl`.
#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "ProcessingPasses/SubSamplingCompaction.hlsl"
