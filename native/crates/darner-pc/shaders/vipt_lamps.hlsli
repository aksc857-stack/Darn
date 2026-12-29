// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental lighting at a secondary hit. See
// VIPT v0.3.4 full_pt/trace.hlsl::lampLight and path.hlsl::onward.
struct LocalLight {
    float3 value;
#ifdef PROOF_TRACE
#ifdef WEIGHTED_LAMPS
    float3 dominant, withoutBeam;
    uint4 signature;
#endif
    float3 source, direction;
    float factor, distance;
    uint number;
    bool retryMode, recovered;
#endif
};

// Native equivalents of full_pt/trace.hlsl::clipped and lampLight.
float roomWeight(uint slot, uint flags, float3 offset) {
    float open = 1;
    [loop] for (uint j=0; j<((flags>>8)&255); ++j) {
        float4 plane = asfloat(snapshot.Load4(lampBounds(slot)+16+j*16));
        float w = saturate(dot(offset,plane.xyz)+plane.w);
        open *= w*w;
    }
    return (flags & 65536) ? 1-open : open;
}

float spotWeight(uint slot, float3 axis, float3 v, float3 l, float r2, inout float distanceTerm) {
    uint4 words = snapshot.Load4(lampBounds(slot));
    float3 lo = f16tof32(words.xyz & 65535), hi = f16tof32(words.xyz >> 16);
    float3 shifted = v + axis * (words.w / 255.0);
    distanceTerm = dot(shifted,shifted) + r2;
    float c = saturate(-dot(l,axis)*lo.x + hi.x);
    float c2 = c*c;
    float cone = c*(c2*c2*(3-2*c2)+c-c2);
    float along = -dot(v,axis);
    float t = saturate(max(0,along-hi.y)*lo.y);
    float width = lerp(hi.z,lo.z,t*t*(3-2*t));
    float x = saturate(width*length(v+axis*along));
    return cone*(1-x*x*(3-2*x));
}

float lampFactor(float d2, float distanceTerm, float inv, float r2, float2 fade, float cosine, float travel, bool later) {
    float x = d2*inv;
    float window = saturate(1 - x*x);
    float close = min(1.0,(later ? 0.04 : 0.0064)*travel*travel);
    return window*window * saturate(fade.x+d2*fade.y) * saturate(cosine) * r2 /
        ((distanceTerm+0.01+close)*3.14159265);
}

#include "vipt_weights.hlsli"

#ifdef WEIGHTED_LAMPS
#include "vipt_projection.hlsli"

#ifdef PROOF_TRACE
uint lightStamp(Candidate q, float3 world) {
    if (!q.score) return 0;
    uint3 location = asuint(int3(round((world + q.direction*q.distance)*32)));
    uint3 power = asuint(q.energy);
    uint4 key = lampMix(uint4(location,q.number) ^ uint4(17,29,43,59));
    uint4 h = lampMix(key ^ uint4(power,0));
    return h.x ^ h.y ^ h.z ^ h.w;
}
#endif

float3 visibleDraw(float3 origin, float3 rho, Candidate q, float sum, inout uint blocked) {
    if (!q.score) return 0;
    RayDesc shadow = {origin,0.004,q.direction,max(q.distance-0.35,0.01)};
    if (viptSkyBlocked(scene,shadow) || viptSkyBlocked(scene1,shadow)) {
        ++blocked;
        return 0;
    }
    // A shadow contributes zero. Do not retry it or redistribute its mass.
    float3 term = rho * q.energy * q.factor;
    if (sum != q.score) term = (term / q.score) * sum;
    return viptSkyFinite(term) ? term : 0;
}
#endif

LocalLight directLamp(float3 p, SurfaceHit h, bool later, bool replay) {
    LocalLight result = (LocalLight)0;
    uint4 header = snapshot.Load4(LAMP_DATA+32);
    if (!header.x || header.x > LAMP_COUNT || any(header.zw != uint2(tick, highTick))) return result;
    float3 delta = asfloat(snapshot.Load3(LAMP_DATA+48)) - asfloat(orderOK.Load3(32));
    if (!viptSkyFinite(delta) || dot(delta,delta) > 1) return result;
    Candidate best = (Candidate)0, runner = (Candidate)0;
    bool retry = (header.y & 2) != 0;
#ifdef PROOF_TRACE
    result.retryMode = retry;
#endif
    // The title's light grid only establishes the frame-wide active set.
    // These private cells are in the producer's camera space, including
    // positions behind the trace camera. Outside, visit every lamp.
    float3 location = (p-delta)/CELL_SIZE + 4;
#ifdef WEIGHTED_LAMPS
    float3 eye = asfloat(snapshot.Load3(LAMP_DATA+48));
    location += cellShift(eye);
    // The fallback changes traversal only. A light must not disappear
    // because moving the camera moved a receiver past the grid's edge.
    bool weighted = (header.y & 4u) != 0;
    bool useCell = weighted && (header.y & 1u) && all(location >= 0) && all(location < 8);
    float3 world = (p + asfloat(orderOK.Load3(32))) / CELL_SIZE;
    Draw even = (Draw)0, odd = (Draw)0;
    uint eligible = 0;
#else
    bool useCell = (header.y & 1) != 0 && all(location >= 0) && all(location < 8);
#endif
    uint address = useCell ? cellAddress(uint3(clamp(location,0,7))) : 0;
    uint word = 0, bits = 0;
#ifdef WEIGHTED_LAMPS
    uint grid=0, drawsInCell=0;
    float blend=0;
    if (useCell && (flags&16)) {
        uint table=orderOK.Load(48);
        if (table) {
            uint at=table+GRID_BYTES*((address-CELLS)/32);
            uint4 g=snapshot.Load4(at);
            if (g.x>0 && g.x<=8 && g.x<g.y && g.y<=header.x && all(g.zw==uint2(tick,highTick))) {
                grid=at+16;
                drawsInCell=g.x;
                float3 border=0.5-abs(frac(world)-0.5);
                blend=smoothstep(0,0.05,min(border.x,min(border.y,border.z)));
#ifdef PROOF_TRACE
                if (!replay) {
                    uint counter;
                    snapshot.InterlockedAdd(GRID_STATS+(blend==1 ? 16 : 20),1,counter);
                    snapshot.InterlockedAdd(GRID_STATS+24,blend==1 ? g.x : g.y,counter);
                    snapshot.InterlockedAdd(GRID_STATS+28,g.y,counter);
                }
#endif
            }
        }
    }
#endif
#ifdef PROOF_TRACE
    uint tested = 0, missing = 0;
#endif
    [loop] for (uint cursor = 0; cursor < header.x; ++cursor) {
        uint i=cursor;
        float compensation=1;
#ifdef PROOF_TRACE
        // Check the conservative bound against *every* light in proof mode.
        bool listed = true;
        [branch] if (useCell) listed = (snapshot.Load(address+4*(i>>5)) & (1u<<(i&31))) != 0;
        tested += uint(listed);
#else
#ifdef WEIGHTED_LAMPS
        [branch] if (blend==1) {
            if (cursor>=drawsInCell) break;
            uint2 choice=snapshot.Load2(grid+8*cursor);
            i=choice.x;
            compensation=asfloat(choice.y);
            if (i>=header.x) break;
        } else
#endif
        [branch] if (useCell) {
            [loop] while (!bits && word < 8) {
                bits = snapshot.Load(address+4*word);
                ++word;
            }
            if (!bits) break;
            i = (word-1)*32 + firstbitlow(bits);
            bits &= bits-1;
            if (i >= header.x) break;
        }
#endif
        uint at = LAMP_DATA + 64 + i*64;
        float4 lamp = asfloat(snapshot.Load4(at));
        float3 centre = lamp.xyz + delta - p;
        float3 v = centre;
        // Nearest point on the finite emitter, not the centre of a tube.
        float4 shape = asfloat(snapshot.Load4(at+48));
        v += shape.xyz * clamp(-dot(v,shape.xyz),-shape.w,shape.w);
        float d2 = dot(v,v);
        if (!(d2>0.0001 && d2*lamp.w<1)) continue;
#ifdef PROOF_TRACE
        missing += uint(!listed);
#ifdef WEIGHTED_LAMPS
        if (!listed) continue;
#endif
#endif
#ifdef WEIGHTED_LAMPS
        // At a face the two neighbouring estimators converge to the
        // full sum. Proof still visits every range to check the masks.
#ifdef PROOF_TRACE
        if (blend>0) {
#else
        if (blend>0 && blend<1) {
#endif
            float chosen=0;
            [loop] for(uint j=0;j<drawsInCell;++j) {
                uint2 item=snapshot.Load2(grid+j*8);
                if (item.x==i) chosen=asfloat(item.y);
            }
            compensation=lerp(1,chosen,blend);
        }
#endif
        if (!(compensation>0 && compensation<=8.001)) continue;
        float4 rgb = asfloat(snapshot.Load4(at+16));
        rgb.rgb *= compensation;
        uint4 params = snapshot.Load4(at+32);
        float3 l = v * rsqrt(d2);
        float cosine = dot(h.geometric,l);
        if (cosine <= 0) continue;
        float distanceTerm = d2;
        uint type = params.w & 255;
        float profile = 1;
        if (type == 1) profile = spotWeight(params.z,shape.xyz,v,l,rgb.a,distanceTerm);
        if (profile <= 0) continue;
        float gain = lampFactor(d2,distanceTerm,lamp.w,rgb.a,asfloat(params.xy),cosine,h.distance,later);
        gain *= profile * roomWeight(params.z,params.w,-centre);
#ifdef WEIGHTED_LAMPS
        bool projected = (params.w & 0x20000u) != 0;
        [branch] if (projected) {
            if (type != 1) continue;
            rgb.rgb *= projectedBeam(params.z,shape.xyz,v,d2);
        }
#endif
        float3 response=responseAt(h,l);
        float score = dot(rgb.rgb*response,float3(.2126,.7152,.0722))*gain;
#ifdef WEIGHTED_LAMPS
        if (weighted && h.finish) rgb.rgb *= response;
#endif
        if (!(score > 0 && isfinite(score))) continue;
        Candidate q = {l, rgb.rgb, sqrt(d2), score, gain, params.z | (type<<8)};
#ifdef WEIGHTED_LAMPS
        if (projected) q.number |= 0x10000u;
        if (weighted) {
            // Evict the previous leader into its own set just once.
            ++eligible;
            if (preferred(q,best)) {
                Candidate old = best;
                best = q;
                q = old;
            }
            if (q.score > 0) {
                if (q.number & 1u) offer(odd,q,world);
                else offer(even,q,world);
            }
            continue;
        }
#endif
        if (preferred(q,best)) {
            runner = best;
            best = q;
        } else if (preferred(q,runner)) runner = q;
    }
#ifdef PROOF_TRACE
    uint ignored;
    if (!replay) {
        snapshot.InterlockedAdd(CELL_STATS,1,ignored);
        if (useCell) snapshot.InterlockedAdd(CELL_STATS+4,1,ignored);
        snapshot.InterlockedAdd(CELL_STATS+8,header.x,ignored);
        snapshot.InterlockedAdd(CELL_STATS+12,tested,ignored);
        if (missing) snapshot.InterlockedAdd(CELL_STATS+16,missing,ignored);
    }
#endif
    if (best.score == 0) return result;
#ifdef PROOF_TRACE
    if (!later && !replay) snapshot.InterlockedAdd(LAMP_STATS+36,1,ignored);
#endif
#ifdef WEIGHTED_LAMPS
    [branch] if (weighted) {
        float3 origin = p + h.geometric*0.012;
        uint blocked = 0;
        float3 rho=h.finish ? 1 : h.reflectance;
        float3 first = visibleDraw(origin,rho,best,best.score,blocked);
        float3 a = visibleDraw(origin,rho,even.lamp,even.sum,blocked);
        float3 b = visibleDraw(origin,rho,odd.lamp,odd.sum,blocked);
        float3 extra = a+b;
        result.value = viptSkyFinite(first+extra) ? first+extra : first;
#ifdef PROOF_TRACE
        if (h.finish && any(result.value>0)) snapshot.InterlockedAdd(FINISH_STATS+20,1,ignored);
        result.dominant = first;
        result.signature = uint4(lightStamp(best,world*CELL_SIZE), lightStamp(even.lamp,world*CELL_SIZE),
            lightStamp(odd.lamp,world*CELL_SIZE), uint(any(first>0)) | (uint(any(a>0))<<1) | (uint(any(b>0))<<2));
        bool mainBeam = (best.number&0x10000u)!=0;
        bool evenBeam = (even.lamp.number&0x10000u)!=0;
        bool oddBeam = (odd.lamp.number&0x10000u)!=0;
        // Hold the draws fixed for the diagnostic. Do not select
        // replacement lights for the removed contribution.
        result.withoutBeam = (mainBeam ? 0 : first) + ((evenBeam ? 0 : a) + (oddBeam ? 0 : b));
        if (!replay && (mainBeam || evenBeam || oddBeam)) {
            snapshot.InterlockedAdd(PROFILE_STATS+12,1,ignored);
            if (any(result.value>result.withoutBeam)) snapshot.InterlockedAdd(PROFILE_STATS+16,1,ignored);
        }
        if (!replay) {
            uint draws = 1 + uint(even.sum>0) + uint(odd.sum>0);
            snapshot.InterlockedAdd(WEIGHT_STATS,1,ignored);
            if (draws>1) snapshot.InterlockedAdd(WEIGHT_STATS+4,1,ignored);
            if (eligible>draws) snapshot.InterlockedAdd(WEIGHT_STATS+8,1,ignored);
            snapshot.InterlockedAdd(WEIGHT_STATS+12,draws,ignored);
            snapshot.InterlockedAdd(WEIGHT_STATS+16,blocked,ignored);
            if (any(extra>0)) snapshot.InterlockedAdd(WEIGHT_STATS+20,1,ignored);
        }
#endif
        return result;
    }
#endif
    RayDesc shadow={p + h.geometric*0.012,0.004,best.direction,max(best.distance-0.35,0.01)};
    if (viptSkyBlocked(scene,shadow) || viptSkyBlocked(scene1,shadow)) {
        if (runner.score == 0) return result;
#ifdef PROOF_TRACE
        if (!replay) snapshot.InterlockedAdd(CELL_STATS+24,1,ignored);
#else
        if (!retry) return result;
#endif
        RayDesc other={shadow.Origin,shadow.TMin,runner.direction,max(runner.distance-0.35,0.01)};
        if (viptSkyBlocked(scene,other) || viptSkyBlocked(scene1,other)) return result;
#ifdef PROOF_TRACE
        if (!replay) snapshot.InterlockedAdd(CELL_STATS+20,1,ignored);
        if (!retry) return result;
        result.recovered = true;
#endif
        best = runner;
    }
    float3 contribution = h.reflectance * best.energy * best.factor;
    if (!viptSkyFinite(contribution)) return result;
    result.value = contribution;
#ifdef PROOF_TRACE
    result.source = best.energy;
    result.direction = best.direction;
    result.number = best.number;
    result.distance = best.distance;
    result.factor = best.factor;
#endif
    return result;
}
