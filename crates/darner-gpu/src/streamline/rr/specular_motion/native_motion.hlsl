#define RS "RootConstants(num32BitConstants=60, b0), DescriptorTable(SRV(t0, numDescriptors=9), UAV(u0, numDescriptors=6))"

cbuffer Capture : register(b0) {
    uint2 render_size;
    uint2 crop_origin;
    uint2 crop_size;
    uint2 padding0;
    uint4 padding1;
    float4 projection_scale;
    float4 jitter;
    float4 current_right;
    float4 current_up;
    float4 current_forward;
    float4 previous_right;
    float4 previous_up;
    float4 previous_forward;
    float4 current_eye_minus_previous_eye;
    float4 instance_rebase_delta;
    float4 depth_coefficients;
    float4 motion_pixel_scale;
};

struct Sample {
    float2 bary;
    float2 position;
    float distance;
};

ByteAddressBuffer current_history : register(t0);
ByteAddressBuffer previous_history : register(t1);
Texture2D<float> current_depth : register(t2);
Texture2D<float> previous_depth : register(t3);
Texture2D<float4> current_normal : register(t4);
Texture2D<float4> previous_normal : register(t5);
Texture2D<float2> scene_motion : register(t6);
Texture2D<float2> base_motion : register(t7);
Texture2D<uint> base_source : register(t8);
RWByteAddressBuffer queued_texels : register(u0);
RWByteAddressBuffer used_instances : register(u1);
RWByteAddressBuffer instance_matches : register(u2);
RWTexture2D<float2> motion_out : register(u3);
RWTexture2D<uint> source_out : register(u4);
RWByteAddressBuffer validation_fault : register(u5);

static const int SEARCH_RADIUS = 12;
static const uint MAX_SUPPORT = 20;

bool native_triangle(uint4 hit, out uint instance_index, out uint triangle_key, out float2 bary) {
    instance_index = hit.y >> 17;
    uint geometry = hit.y & 1023;
    uint primitive = (hit.z >> 11) & 131071;
    triangle_key = (geometry << 17) | primitive;
    bary = float2(hit.z & 2047, (hit.x >> 16) & 2047);
    uint ray_t = hit.x & 32767;
    return (hit.w & 0xa0000000) == 0x80000000 && (hit.z & 0xa0000000) == 0x80000000
        && instance_index != 32767 && geometry != 1023 && primitive != 131071
        && ray_t > 0 && ray_t < 0x7bff && bary.x + bary.y <= 2048;
}

bool smooth_plane(float4 normal, float depth) {
    float squared_length = dot(normal.xyz, normal.xyz);
    return all(isfinite(normal)) && normal.w >= 0.0 && normal.w <= 0.07 && squared_length >= 0.98 && squared_length <= 1.02
        && isfinite(depth) && depth > 0.0;
}

float2 view_plane(float2 pixel, float2 signed_jitter, float2 focal) {
    float2 uv = (pixel + float2(crop_origin) + 0.5 - signed_jitter) / float2(render_size);
    return (uv - 0.5) * float2(2.0, -2.0) / focal;
}

bool supports_query(Sample samples[MAX_SUPPORT], uint count, float2 query) {
    [loop] for (uint i = 0; i < count; ++i) {
        float2 offset = samples[i].bary - query;
        if (all(offset == 0)) {
            return true;
        }
        bool positive = false, negative = false;
        [loop] for (uint j = 0; j < count; ++j) {
            float2 other = samples[j].bary - query;
            float cross_product = offset.x * other.y - offset.y * other.x;
            positive = positive || cross_product > 0.0;
            negative = negative || cross_product < 0.0;
            if (positive && negative) {
                break;
            }
        }
        if (!(positive && negative)) {
            return false;
        }
    }
    return true;
}

bool fit(Sample samples[MAX_SUPPORT], uint count, float2 query, bool train_only, out float2 prediction,
        out float2 gradient_x, out float2 gradient_y, out float2 spread) {
    prediction = gradient_x = gradient_y = 0.0;
    float2 maximum = -2048.0, minimum = 2048.0;
    [loop] for (uint i = 0; i < count; ++i) {
        float2 offset = samples[i].bary - query;
        maximum = max(maximum, offset);
        minimum = min(minimum, offset);
    }
    spread = max(1.0, max(abs(minimum), abs(maximum)));
    if (any(minimum > 2.0) || any(maximum < -2.0)) {
        return false;
    }
    float2 sum_q = 0.0, sum_p = 0.0, sum_qp_x = 0.0, sum_qp_y = 0.0;
    float3 sum_qq = 0.0;
    uint used = 0;
    [loop] for (uint j = 0; j < count; ++j) {
        if (train_only && j % 3 == 0) {
            continue;
        }
        float2 q = (samples[j].bary - query) / spread;
        float2 p = samples[j].position;
        sum_q += q;
        sum_p += p;
        sum_qq += float3(q.x * q.x, q.x * q.y, q.y * q.y);
        sum_qp_x += q.x * p;
        sum_qp_y += q.y * p;
        ++used;
    }
    if (used < 6) {
        return false;
    }
    float2 mean_q = sum_q / used;
    float2 mean_p = sum_p / used;
    float3 covariance = sum_qq - float3(sum_q.x * mean_q.x, sum_q.x * mean_q.y, sum_q.y * mean_q.y);
    float2 cov_x = sum_qp_x - sum_q.x * mean_p;
    float2 cov_y = sum_qp_y - sum_q.y * mean_p;
    float determinant = covariance.x * covariance.z - covariance.y * covariance.y;
    float trace = covariance.x + covariance.z;
    if (!(determinant > max(1e-5, 0.0016 * trace * trace))) {
        return false;
    }
    gradient_x = (covariance.z * cov_x - covariance.y * cov_y) / determinant;
    gradient_y = (covariance.x * cov_y - covariance.y * cov_x) / determinant;
    prediction = mean_p - gradient_x * mean_q.x - gradient_y * mean_q.y;
    return all(isfinite(prediction));
}

bool solve_samples(Sample samples[MAX_SUPPORT], uint count, float2 query, out float2 prediction) {
    prediction = 0;
    float2 gradient_x, gradient_y, spread;
    if (count < 10 || !supports_query(samples, count, query)
            || !fit(samples, count, query, true, prediction, gradient_x, gradient_y, spread)) {
        return false;
    }
    float errors[7];
    uint held = 0;
    [loop] for (uint j = 0; j < count; j += 3) {
        float2 q = (samples[j].bary - query) / spread;
        float error = length(prediction + gradient_x * q.x + gradient_y * q.y - samples[j].position);
        uint i = held;
        [loop] for (uint move = 0; move < 7; ++move) {
            if (i == 0) {
                break;
            }
            if (errors[i - 1] <= error) {
                break;
            }
            errors[i] = errors[i - 1];
            --i;
        }
        errors[i] = error;
        ++held;
    }
    float quantile = 0.9 * (held - 1);
    float p90 = lerp(errors[(uint)floor(quantile)], errors[(uint)ceil(quantile)], frac(quantile));
    return p90 <= 0.65 && fit(samples, count, query, false, prediction, gradient_x, gradient_y, spread);
}

void insert_sample(inout Sample samples[MAX_SUPPORT], inout uint count, float2 bary, float2 position, float distance) {
    uint i = min(count, MAX_SUPPORT - 1);
    [loop] for (uint move = 0; move < MAX_SUPPORT; ++move) {
        if (i == 0) {
            break;
        }
        if (samples[i - 1].distance <= distance) {
            break;
        }
        samples[i] = samples[i - 1];
        --i;
    }
    samples[i].bary = bary;
    samples[i].position = position;
    samples[i].distance = distance;
    count = min(count + 1, MAX_SUPPORT);
}


static const uint SNAPSHOT_BYTES = 47384768;
static const uint EVALUATION = 128;
static const uint WORDS = 512;
static const uint OWNERS = 24883712;
static const uint ARGUMENTS = 33178112;
static const uint GROUPS = 33178128;
static const uint PIXELS = 33466128;
static const uint TLAS231 = 44763296;
static const uint VERSIONS = 46860464;
static const uint MAGIC = 0x52524854;
static const uint SUBMITTED_TLAS = 2;
static const uint TEXELS = 1920 * 1080;
static const uint SAME_FRAME_LIMIT = 8192;

bool valid_snapshot(ByteAddressBuffer history, float2 expected_jitter) {
    uint bytes;
    history.GetDimensions(bytes);
    if (bytes != SNAPSHOT_BYTES) {
        return false;
    }
    uint4 producer = history.Load4(0);
    uint4 evaluation = history.Load4(EVALUATION);
    if (producer.x != MAGIC || evaluation.x != MAGIC || producer.y != evaluation.y || history.Load(64) != SUBMITTED_TLAS
            || any(producer.zw != history.Load2(EVALUATION + 16)) || history.Load(EVALUATION + 64) != 0
            || any(history.Load2(24) != uint2(1920, 1080)) || any(history.Load2(EVALUATION + 32) != uint2(1920, 1080))) {
        return false;
    }
    float2 producer_jitter = asfloat(history.Load2(16));
    float2 evaluation_jitter = asfloat(history.Load2(EVALUATION + 24));
    float3 producer_eye = asfloat(history.Load3(40));
    float3 evaluation_eye = asfloat(history.Load3(EVALUATION + 40));
    float3 producer_forward = asfloat(history.Load3(52));
    float3 evaluation_forward = asfloat(history.Load3(EVALUATION + 52));
    return all(isfinite(producer_jitter)) && all(isfinite(evaluation_jitter)) && all(isfinite(expected_jitter))
        && all(abs(producer_jitter - evaluation_jitter) <= 0.015)
        && all(abs(evaluation_jitter - expected_jitter) <= 0.015)
        && length(producer_eye - evaluation_eye) <= 0.001
        && all(isfinite(producer_forward)) && all(isfinite(evaluation_forward))
        && abs(dot(producer_forward, producer_forward) - 1.0) < 0.002
        && abs(dot(evaluation_forward, evaluation_forward) - 1.0) < 0.002
        && length(producer_forward - evaluation_forward) <= 0.000175;
}

bool paired_snapshots() {
    if (!valid_snapshot(current_history, jitter.xy) || !valid_snapshot(previous_history, jitter.zw)) {
        return false;
    }
    uint4 current = current_history.Load4(EVALUATION + 8);
    uint4 previous = previous_history.Load4(EVALUATION + 8);
    uint next = previous.x + 1;
    uint clock_step = current_history.Load(EVALUATION + 4) - previous_history.Load(EVALUATION + 4);
    return current.x == next && current.y == previous.y + (next == 0 ? 1 : 0)
        && (previous.y != 0xffffffff || next != 0) && all(current.zw == previous.zw)
        && clock_step > 0 && clock_step <= 2;
}

uint4 load_hit(ByteAddressBuffer history, uint texel_index) {
    return uint4(history.Load3(WORDS + 12 * texel_index), history.Load(OWNERS + 4 * texel_index));
}

void queue_fault(uint code) {
    uint ignored;
    validation_fault.InterlockedOr(0, code, ignored);
}

[RootSignature(RS)]
[numthreads(256, 1, 1)]
void ClearHistoryMaps(uint3 id : SV_DispatchThreadID) {
    if (id.x >= TEXELS) {
        return;
    }
    queued_texels.Store(id.x * 4, 0);
    queued_texels.Store((TEXELS + id.x) * 4, 0);
    if (id.x < 32768) {
        used_instances.Store(id.x * 4, 0);
        instance_matches.Store(id.x * 4, 0);
    }
    if (id.x == 0) {
        validation_fault.Store(0, 0);
    }
}

groupshared uint valid_pair;

void mark_group(ByteAddressBuffer history, uint index, uint slice) {
    uint3 arguments = history.Load3(ARGUMENTS);
    uint2 limits = history.Load2(32);
    if (any(arguments.yz != uint2(1, 1)) || arguments.x > limits.x || limits.x > 72000 || limits.y > 2300000) {
        if (index == 0) {
            queue_fault(2);
        }
        return;
    }
    if (index >= arguments.x) {
        return;
    }
    uint group = history.Load(GROUPS + 4 * index);
    uint start = group & 0x7ffffff;
    uint count = group >> 27;
    count = count == 0 ? 32 : count;
    if (start + count > limits.y) {
        queue_fault(2);
        return;
    }
    [loop] for (uint lane = 0; lane < count; ++lane) {
        uint xy = history.Load(PIXELS + 4 * (start + lane));
        uint2 texel = uint2(xy & 0xffff, xy >> 16);
        if (any(texel >= uint2(1920, 1080))) {
            queue_fault(4);
            continue;
        }
        uint linear_index = texel.y * 1920 + texel.x;
        uint instance_index, triangle_key;
        float2 bary;
        if (!native_triangle(load_hit(history, linear_index), instance_index, triangle_key, bary)) {
            continue;
        }
        uint ignored;
        queued_texels.InterlockedAdd((slice * TEXELS + linear_index) * 4, 1, ignored);
        if (slice == 0) {
            used_instances.InterlockedOr(instance_index * 4, 1, ignored);
        }
    }
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void mark_queue(uint3 id : SV_DispatchThreadID, uint local_id : SV_GroupIndex) {
    if (local_id == 0) {
        valid_pair = paired_snapshots() && all(render_size == uint2(1920, 1080))
            && all(crop_origin == 0) && all(crop_size == render_size) ? 1 : 0;
        if (valid_pair == 0 && id.x == 0 && id.y == 0) {
            queue_fault(1);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (valid_pair == 0 || id.y > 1) {
        return;
    }
    if (id.y == 0) {
        mark_group(current_history, id.x, 0);
    } else {
        mark_group(previous_history, id.x, 1);
    }
}

bool version_for(ByteAddressBuffer history, uint2 address, out uint2 generation) {
    generation = 0;
    uint2 header = history.Load2(VERSIONS);
    if (header.x != 1 || header.y > 32768 || all(address == 0)) {
        return false;
    }
    uint low = 0, high = header.y;
    [loop] while (low < high) {
        uint middle = low + (high - low) / 2;
        uint4 row = history.Load4(VERSIONS + 16 + middle * 16);
        if (all(row.xy == address)) {
            generation = row.zw;
            return true;
        }
        if (row.y < address.y || (row.y == address.y && row.x < address.x)) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    return false;
}

bool same_static_descriptor(ByteAddressBuffer a, uint ai, ByteAddressBuffer b, uint bi) {
    uint ia = TLAS231 + 16 + ai * 64;
    uint ib = TLAS231 + 16 + bi * 64;
    uint4 da = a.Load4(ia + 48);
    uint4 db = b.Load4(ib + 48);
    if (any(da.zw != db.zw) || (da.x >> 24) != (db.x >> 24)) {
        return false;
    }
    float4 x = asfloat(a.Load4(ia));
    float4 y = asfloat(a.Load4(ia + 16));
    float4 z = asfloat(a.Load4(ia + 32));
    float4 px = asfloat(b.Load4(ib));
    float4 py = asfloat(b.Load4(ib + 16));
    float4 pz = asfloat(b.Load4(ib + 32));
    float3 translation = float3(x.w - px.w, y.w - py.w, z.w - pz.w);
    return all(abs(x.xyz - px.xyz) <= 5e-5) && all(abs(y.xyz - py.xyz) <= 5e-5)
        && all(abs(z.xyz - pz.xyz) <= 5e-5) && length(translation - instance_rebase_delta.xyz) <= 0.002;
}

[RootSignature(RS)]
[numthreads(32, 1, 1)]
void prepare_instances(uint3 id : SV_DispatchThreadID) {
    if (validation_fault.Load(0) != 0 || id.x >= SAME_FRAME_LIMIT) {
        return;
    }
    uint4 current = current_history.Load4(TLAS231);
    uint4 previous = previous_history.Load4(TLAS231);
    if (current.w != 1 || previous.w != 1 || current.x > SAME_FRAME_LIMIT || previous.x > SAME_FRAME_LIMIT) {
        if (id.x == 0) {
            queue_fault(8);
        }
        return;
    }
    if (id.x >= current.x || used_instances.Load(id.x * 4) == 0) {
        return;
    }
    uint2 address = current_history.Load2(TLAS231 + 16 + id.x * 64 + 56);
    uint2 generation, previous_gen;
    if (!version_for(current_history, address, generation) || !version_for(previous_history, address, previous_gen)
            || any(generation != previous_gen)) {
        return;
    }
    uint match = 0;
    [loop] for (uint i = 0; i < previous.x; ++i) {
        if (same_static_descriptor(current_history, id.x, previous_history, i)) {
            if (match != 0) {
                return;
            }
            match = i + 1;
        }
    }
    if (match == 0) {
        return;
    }
    [loop] for (uint j = 0; j < current.x; ++j) {
        if (j != id.x && same_static_descriptor(current_history, j, previous_history, match - 1)) {
            return;
        }
    }
    instance_matches.Store(id.x * 4, match);
}

float linear_depth(float hardware, float2 coefficients) {
    if (!isfinite(hardware) || hardware < 0 || hardware > 1) {
        return 0;
    }
    return coefficients.y / (hardware + coefficients.x);
}

bool native_override(uint2 texel, out float2 motion) {
    motion = 0;
    uint linear_index = texel.y * 1920 + texel.x;
    if (queued_texels.Load(linear_index * 4) != 1 || !all(isfinite(motion_pixel_scale.xy)) || any(motion_pixel_scale.xy == 0)
            || !all(isfinite(projection_scale)) || any(projection_scale <= 0)) {
        return false;
    }
    uint instance_index, triangle_key;
    float2 query;
    if (!native_triangle(load_hit(current_history, linear_index), instance_index, triangle_key, query)
            || instance_index >= SAME_FRAME_LIMIT) {
        return false;
    }
    uint match = instance_matches.Load(instance_index * 4);
    if (match == 0) {
        return false;
    }
    float4 normal = current_normal.Load(int3(texel, 0));
    float depth = linear_depth(current_depth.Load(int3(texel, 0)), depth_coefficients.xy);
    float2 primary = scene_motion.Load(int3(texel, 0)) * motion_pixel_scale.xy;
    if (!smooth_plane(normal, depth) || !all(isfinite(primary))) {
        return false;
    }
    float2 current_ray = view_plane(float2(texel), jitter.xy, projection_scale.xy);
    float3 surface_point = current_eye_minus_previous_eye.xyz + depth
        * (current_right.xyz * current_ray.x + current_up.xyz * current_ray.y + current_forward.xyz);
    float2 center = float2(texel) + primary + jitter.zw - jitter.xy;
    if (any(center < -SEARCH_RADIUS) || any(center > float2(render_size) + SEARCH_RADIUS)) {
        return false;
    }
    int2 middle = int2(round(center));
    int2 first = max(0, middle - SEARCH_RADIUS);
    int2 last = min(int2(render_size) - 1, middle + SEARCH_RADIUS);
    Sample samples[MAX_SUPPORT];
    uint count = 0;
    [loop] for (int y = first.y; y <= last.y; ++y) {
        [loop] for (int x = first.x; x <= last.x; ++x) {
            uint old_linear = y * 1920 + x;
            if (queued_texels.Load((TEXELS + old_linear) * 4) != 1) {
                continue;
            }
            uint old_index, old_triangle;
            float2 bary;
            if (!native_triangle(load_hit(previous_history, old_linear), old_index, old_triangle, bary)
                    || old_index + 1 != match || old_triangle != triangle_key) {
                continue;
            }
            float distance = dot(bary - query, bary - query);
            if (count == MAX_SUPPORT && distance >= samples[MAX_SUPPORT - 1].distance) {
                continue;
            }
            int3 address = int3(x, y, 0);
            float4 normal_old = previous_normal.Load(address);
            float depth_old = linear_depth(previous_depth.Load(address), depth_coefficients.zw);
            if (!smooth_plane(normal_old, depth_old) || dot(normal.xyz, normal_old.xyz) < 0.995) {
                continue;
            }
            float2 pixel = float2(x, y);
            float2 previous_ray = view_plane(pixel, jitter.zw, projection_scale.zw);
            float3 point_old = depth_old * (previous_right.xyz * previous_ray.x + previous_up.xyz * previous_ray.y + previous_forward.xyz);
            if (!(abs(dot(normal.xyz, point_old - surface_point)) <= 0.02)) {
                continue;
            }
            insert_sample(samples, count, bary, pixel - center, distance);
        }
    }
    float2 prediction;
    if (!solve_samples(samples, count, query, prediction)) {
        return false;
    }
    float2 previous_pixel = prediction + center;
    if (any(abs(prediction) > SEARCH_RADIUS) || any(previous_pixel < 0) || any(previous_pixel >= float2(render_size))) {
        return false;
    }
    motion = (previous_pixel - float2(texel) + jitter.xy - jitter.zw) / motion_pixel_scale.xy;
    return all(isfinite(motion));
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void merge_motion(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= uint2(1920, 1080))) {
        return;
    }
    uint source = base_source.Load(int3(id.xy, 0));
    float2 motion;
    if (source != 1 && validation_fault.Load(0) == 0) {
        if (native_override(id.xy, motion)) {
            motion_out[id.xy] = motion;
            source_out[id.xy] = 14;
            return;
        }
    }
    motion_out[id.xy] = base_motion.Load(int3(id.xy, 0));
    source_out[id.xy] = source;
}
