#define RS "RootConstants(num32BitConstants=4,b0), DescriptorTable(SRV(t0,flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE)), DescriptorTable(SRV(t1,flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE)), UAV(u0)"

cbuffer Layout : register(b0) {
    uint2 offsets;
    uint max_instances;
    uint sidecar_bytes;
};

ByteAddressBuffer first : register(t0);
ByteAddressBuffer second : register(t1);
RWByteAddressBuffer mailbox : register(u0);

groupshared uint valid_count;

uint4 read_header(ByteAddressBuffer source) {
    uint bytes = 0;
    source.GetDimensions(bytes);
    uint4 header = 0;
    if (bytes == sidecar_bytes) {
        uint4 candidate = source.Load4(0);
        if (candidate.w == 1 && candidate.x != 0 && candidate.x <= max_instances && any(candidate.yz != 0)) {
            header = candidate;
        }
    }
    return header;
}

void copy_row(ByteAddressBuffer source, uint destination, uint at) {
    [unroll] for (uint word = 0; word < 64; word += 16) {
        mailbox.Store4(destination + at + word, source.Load4(at + word));
    }
}

[RootSignature(RS)]
[numthreads(128, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint destination = offsets[group.y];
    if (lane == 0) {
        uint4 header = group.y == 0 ? read_header(first) : read_header(second);
        valid_count = header.x;
        if (id.x == 0) {
            mailbox.Store4(destination, header);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (id.x == 0 || id.x > valid_count) {
        return;
    }
    uint at = 16 + 64 * (id.x - 1);
    if (group.y == 0) {
        copy_row(first, destination, at);
    } else {
        copy_row(second, destination, at);
    }
}
