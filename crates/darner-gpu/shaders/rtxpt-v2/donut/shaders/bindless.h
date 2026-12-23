// Minimal D3D12 stub replacing Donut's bindless.h so unmodified RTXPT-v2 compiles cleanly.
#ifndef __DONUT_SHADERS_BINDLESS_H__
#define __DONUT_SHADERS_BINDLESS_H__
#ifndef VK_BINDING
#define VK_BINDING(reg, set)
#endif
#ifndef VK_PUSH_CONSTANT
#define VK_PUSH_CONSTANT
#endif

struct GeometryData
{
    uint numIndices;
    uint numVertices;
    int indexBufferIndex;
    uint indexOffset;

    int vertexBufferIndex;
    uint positionOffset;
    uint prevPositionOffset;
    uint texCoord1Offset;

    uint texCoord2Offset;
    uint normalOffset;
    uint tangentOffset;
    uint curveRadiusOffset;

    uint materialIndex;
    uint pad0;
    uint pad1;
    uint pad2;
};

struct InstanceData
{
    uint flags;
    uint firstGeometryInstanceIndex;
    uint firstGeometryIndex;
    uint numGeometries;

    float3x4 transform;
    float3x4 prevTransform;
};

static const uint c_SizeOfTriangleIndices = 12;
static const uint c_SizeOfPosition = 12;
static const uint c_SizeOfTexcoord = 8;
#endif
