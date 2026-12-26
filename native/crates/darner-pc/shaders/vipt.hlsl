// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from noasden/VIPT v0.3.4, 4d0d78e00983d2db87663c92fe5574123bb2f235,
// crates/larp-gpu/src/full_pt/trace.hlsl (intersect1, intersect).
// Diagnostic only. Trace the near structures independently, treat triangles as
// opaque instead of evaluating materials, and keep both distances. No far scene.
cbuffer Frame : register(b0) {
    uint2 frame;
    uint2 size;
    float3 right;
    float3 up;
    float3 forward;
};
RaytracingAccelerationStructure scene : register(t0);
RaytracingAccelerationStructure scene1 : register(t1);
RWByteAddressBuffer samples : register(u0);

float distanceIn(bool second, float3 direction)
{
    RayDesc ray = { float3(0, 0, 0), 0.05, direction, 250.0 };
    RayQuery<RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> query;
    if (second) query.TraceRayInline(scene1, RAY_FLAG_NONE, 0xda, ray);
    else query.TraceRayInline(scene, RAY_FLAG_NONE, 0xda, ray);
    while (query.Proceed()) {}
    return query.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? query.CommittedRayT() : 0.0;
}

[RootSignature("RootConstants(num32BitConstants=16,b0), SRV(t0), SRV(t1), UAV(u0)")]
[numthreads(8, 8, 1)]
void main(uint2 cell : SV_GroupThreadID, uint lane : SV_GroupIndex)
{
    float2 pixel = floor((cell + 0.5) * size / 8.0) + 0.5;
    float2 ndc = pixel / size * float2(2, -2) + float2(-1, 1);
    float3 ray = normalize(forward + ndc.x * right + ndc.y * up);
    float2 hits = float2(distanceIn(false, ray), distanceIn(true, ray));
    samples.Store4(16 * lane, uint4(frame, asuint(hits)));
}
