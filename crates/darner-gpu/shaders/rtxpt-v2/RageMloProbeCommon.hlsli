// Shared sealed-MLO canopy & enclosure probes for `V2CamMloProbe.hlsl` and `V2GlassRefl.hlsl`.
// Zero aliased texture/UAV assumptions: reads ONLY `SceneBVH`, `t_RageRouting`, `t_RageInstances`,
// and `g_Const.view` / `g_Const.ptConsts.camera`.

#ifndef __RAGE_MLO_PROBE_COMMON_HLSLI__
#define __RAGE_MLO_PROBE_COMMON_HLSLI__

// Unified hardware `RAY_FLAG_NONE` sealed-MLO shell probe shared by `V2CamMloProbeCS`
// and `V2GlassReflCS`: opaque `roomId != 0` MLO shells commit directly via `CommittedInstanceID()`,
// stepping past at most `maxSteps - 1` `roomId == 0` small props (lamps, beams, pitchers), while
// STOPPING immediately on solid static exterior architecture (`(hitMask & 0xC0) != 0 && roomId == 0`)
// so outdoor porch soffits & stucco walls NEVER punch through into adjacent/upstairs MLO rooms (BUG-46)!
inline bool CamProbeRayHitsMloShellEx(float3 originW, float3 dir, float maxT, bool allowPortal, uint maxSteps)
{
    uint rejectMask = allowPortal ? 0x4100u : 0x5100u;
    float tMin = 0.01f;
    [loop]
    for (uint step = 0u; step < maxSteps; ++step)
    {
        if (tMin >= maxT)
            return false;
        RayDesc cr;
        cr.Origin = originW;
        cr.Direction = dir;
        cr.TMin = tMin;
        cr.TMax = maxT;
#if DARNER_DXR12_OMM
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> cq;
#else
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> cq;
#endif
        cq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, cr);
        bool hitPortal = false;
        while (cq.Proceed())
        {
            if (cq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                uint cRoute = RageRouteIndex(
                    cq.CandidateInstanceContributionToHitGroupIndex(),
                    cq.CandidateGeometryIndex());
                uint w0 = t_RageRouting.Load(cRoute * 116u);
                if ((w0 & rejectMask) == 0u)
                {
                    if (allowPortal && (w0 & 0x1000u) != 0u)
                    {
                        hitPortal = true;
                        cq.CommitNonOpaqueTriangleHit();
                        cq.Abort();
                        break;
                    }
                    if (RageReadSecondaryRoomIdFromInstId(cq.CandidateInstanceID()) != 0u)
                    {
                        cq.CommitNonOpaqueTriangleHit();
                        cq.Abort();
                        break;
                    }
                }
            }
        }
        if (hitPortal)
            return true;
        if (cq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
            return false;
        if (RageReadSecondaryRoomIdFromInstId(cq.CommittedInstanceID()) != 0u)
            return true;
        // BUG-46: Stop immediately on solid static exterior building architecture (`0x80` OR `0x40`/`0x60`
        // overhangs/walls when `roomId == 0`) — never step through motel walkway overhangs or stucco walls!
        uint hitMask = (t_RageInstances.Load(cq.CommittedInstanceIndex() * 64u + 48u) >> 24u) & 0xFFu;
        if ((hitMask & 0xC0u) != 0u)
            return false;
        tMin = cq.CommittedRayT() + 0.01f;
    }
    return false;
}

inline bool CamProbeRayHitsMloShell(float3 originW, float3 dir, float maxT, bool allowPortal)
{
    return CamProbeRayHitsMloShellEx(originW, dir, maxT, allowPortal, 4u);
}

// BUG-27 + BUG-46: True 3D MLO room enclosure check. Walking outdoors under a stilt house wooden
// deck or L-shaped 2-story motel walkway overhang has `roomId == 0` ground below and open air on
// at least two sides, whereas every genuine MLO interior room has an MLO floor directly below
// (`-Z`, `roomId != 0`) OR camera-aligned forward + >= 3/4 horizontal MLO walls/portals!
inline bool CamProbeHasMloEnclosure(float3 posW, float3 fwdN, float3 rightN)
{
    // 1. Direct downward floor check (max 1 step past a small rug/prop, never punching through decks):
    if (CamProbeRayHitsMloShellEx(posW, float3(0.0f, 0.0f, -1.0f), 6.0f, false, 2u))
        return true;
    // 2. Camera-aligned horizontal wall/portal enclosure: inside an MLO room, forward MUST hit an
    //    MLO wall/portal and at least 3 of 4 horizontal directions (`fwd, +right, -right, -fwd`)
    //    must hit MLO walls/portals (even if 1 behind-camera wall is frustum-culled!).
    float3 hDirs[4] = {
        normalize(float3(fwdN.xy, 0.05f)),
        normalize(float3(rightN.xy, 0.05f)),
        normalize(float3(-rightN.xy, 0.05f)),
        normalize(float3(-fwdN.xy, 0.05f))
    };
    if (!CamProbeRayHitsMloShellEx(posW, hDirs[0], 20.0f, true, 2u))
        return false;
    uint hHits = 1u;
    [loop]
    for (uint hi = 1u; hi < 4u; ++hi)
    {
        if (CamProbeRayHitsMloShellEx(posW, hDirs[hi], 20.0f, true, 2u))
        {
            hHits++;
            if (hHits >= 3u)
                return true;
        }
    }
    return false;
}

inline bool CamProbePointInSealedMloCanopy(float3 posW, out bool outHitCeil, float3 fwdN, float3 rightN)
{
    outHitCeil = false;
    uint hits = 0u;
    [loop]
    for (uint di = 0u; di < 5u; ++di)
    {
        float3 d;
        bool allowPortal;
        if (di == 0u)
        {
            d = float3(0.0f, 0.0f, 1.0f);
            allowPortal = false;
        }
        else
        {
            float ang = float(di - 1u) * 1.57079633f + 0.78539816f;
            d = float3(0.45f * cos(ang), 0.45f * sin(ang), 0.89302855f);
            allowPortal = true;
        }
        bool hit = CamProbeRayHitsMloShell(posW, d, 16.0f, allowPortal);
        if (di == 0u)
        {
            if (!hit)
                return false;
            outHitCeil = true;
        }
        else
        {
            if (hit)
            {
                hits++;
                if (hits >= 3u)
                    return CamProbeHasMloEnclosure(posW, fwdN, rightN);
            }
            if (hits + (4u - di) < 3u)
                return false;
        }
    }
    return (hits >= 3u) && CamProbeHasMloEnclosure(posW, fwdN, rightN);
}

inline bool CamProbePointInSealedMloCanopy(float3 posW, out bool outHitCeil)
{
    float3 right = float3(
        g_Const.view.matWorldToView[0][0],
        g_Const.view.matWorldToView[1][0],
        g_Const.view.matWorldToView[2][0]);
    float rl = length(right);
    float3 rightN = (rl > 1e-4f) ? (right / rl) : float3(1.0f, 0.0f, 0.0f);
    float3 fwd = -float3(
        g_Const.view.matWorldToView[0][2],
        g_Const.view.matWorldToView[1][2],
        g_Const.view.matWorldToView[2][2]);
    float fl = length(fwd);
    float3 fwdN = (fl > 1e-4f) ? (fwd / fl) : float3(0.0f, 1.0f, 0.0f);
    return CamProbePointInSealedMloCanopy(posW, outHitCeil, fwdN, rightN);
}

inline bool CamOffsetCrossesMloPortal(float3 a, float3 b)
{
    float3 delta = b - a;
    float dist = length(delta);
    if (!(dist > 1e-4f) || !isfinite(dist))
        return false;
    RayDesc pr;
    pr.Origin = a;
    pr.Direction = delta / dist;
    pr.TMin = 0.0005f;
    pr.TMax = dist + 0.002f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> pq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> pq;
#endif
    // BUG-46: Widen mask `0xCAu -> 0xCEu` to also block stepping through dynamic exterior doors (`0x04`).
    pq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCEu, pr);
    while (pq.Proceed())
    {
        if (pq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                pq.CandidateInstanceContributionToHitGroupIndex(),
                pq.CandidateGeometryIndex());
            uint w0 = t_RageRouting.Load(cRoute * 116u);
            if ((w0 & 0x1000u) != 0u)
            {
                pq.Abort();
                return true;
            }
            if ((w0 & 0x5100u) == 0u)
                pq.CommitNonOpaqueTriangleHit();
        }
    }
    // BUG-27: Never allow offset probes (`fwdN * 0.60..1.60 m`) to teleport through solid opaque
    // exterior walls or wooden stilt-house decks into an adjacent/upstairs MLO room!
    return (pq.CommittedStatus() == COMMITTED_TRIANGLE_HIT);
}

inline bool CamProbeRayEscapesOpenSky(float3 originW, float3 dir)
{
    RayDesc sr;
    sr.Origin = originW;
    sr.Direction = dir;
    sr.TMin = 0.02f;
    sr.TMax = 40.0f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> sq;
#endif
    sq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, sr);
    bool hitPortal = false;
    while (sq.Proceed())
    {
        if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                sq.CandidateInstanceContributionToHitGroupIndex(),
                sq.CandidateGeometryIndex());
            uint w0 = t_RageRouting.Load(cRoute * 116u);
            if ((w0 & 0x1000u) != 0u)
            {
                hitPortal = true;
                sq.Abort();
                break;
            }
            if ((w0 & 0x5100u) == 0u && RageReadSecondaryRoomIdFromInstId(sq.CandidateInstanceID()) != 0u)
            {
                sq.CommitNonOpaqueTriangleHit();
                sq.Abort();
                break;
            }
        }
    }
    return !hitPortal && (sq.CommittedStatus() == COMMITTED_NOTHING);
}

inline bool CamIsInSealedMloRoom()
{
    float3 camP = g_Const.ptConsts.camera.PosW;
    float3 right = float3(
        g_Const.view.matWorldToView[0][0],
        g_Const.view.matWorldToView[1][0],
        g_Const.view.matWorldToView[2][0]);
    float rl = length(right);
    float3 rightN = (rl > 1e-4f) ? (right / rl) : float3(1.0f, 0.0f, 0.0f);
    float3 fwd = -float3(
        g_Const.view.matWorldToView[0][2],
        g_Const.view.matWorldToView[1][2],
        g_Const.view.matWorldToView[2][2]);
    float fl = length(fwd);
    float3 fwdN = (fl > 1e-4f) ? (fwd / fl) : float3(0.0f, 1.0f, 0.0f);

    // BUG-46: Topological in-frustum open-sky early-out: if the camera is NOT standing over an MLO
    // floor (`-Z`) AND >= 2/3 forward-upward in-frustum sightlines escape cleanly to open sky with
    // zero MLO hits & zero `0x1000` portals, the camera is provably OUTDOORS -> immediately return false!
    if (!CamProbeRayHitsMloShellEx(camP, float3(0.0f, 0.0f, -1.0f), 6.0f, false, 2u))
    {
        uint openCnt = 0u;
        float3 skyDirs[3] = {
            normalize(fwdN + float3(0.0f, 0.0f, 0.15f)),
            normalize(fwdN + rightN * 0.35f + float3(0.0f, 0.0f, 0.15f)),
            normalize(fwdN - rightN * 0.35f + float3(0.0f, 0.0f, 0.15f))
        };
        [unroll]
        for (uint si = 0u; si < 3u; ++si)
        {
            if (CamProbeRayEscapesOpenSky(camP, skyDirs[si]))
                openCnt++;
        }
        if (openCnt >= 2u)
            return false;
    }

    // BUG-20 + BUG-46: Probe forward along the camera's unobstructed sightline (`0.60 / 1.10 / 1.60 m`)
    // even when the ceiling directly above `camera.PosW` is frustum-culled behind the near plane.
    float3 offsets[7] = {
        float3(0.0f, 0.0f, 0.0f),
        rightN * 0.25f,
        -rightN * 0.25f,
        fwdN * 0.25f,
        fwdN * 0.60f,
        fwdN * 1.10f,
        fwdN * 1.60f
    };
    [loop]
    for (uint attempt = 0u; attempt < 7u; ++attempt)
    {
        if (attempt >= 4u && fl <= 1e-4f)
            break;
        float3 probeP = camP + offsets[attempt];
        if (attempt > 0u && CamOffsetCrossesMloPortal(camP, probeP))
            continue;
        bool hitCeil = false;
        if (CamProbePointInSealedMloCanopy(probeP, hitCeil, fwdN, rightN))
            return true;
    }
    return false;
}

inline bool GlassFrontSideIsInsideMlo(float3 glassPosW, float3 V, bool camInMlo)
{
    if (!camInMlo)
        return false;
    // Camera is inside a sealed MLO room: check if `camera.PosW -> glassPosW` crosses a `0x1000`
    // MLO portal. If NOT, the glass sits in the same sealed room -> fast-path `true`.
    // If it DOES cross a `0x1000` portal, distinguish an interior-to-interior doorway from an
    // interior-to-exterior doorway looking out at an outdoor windshield by testing the MLO canopy
    // 5 cm on the camera-facing air side (`glassPosW + V * 0.05`).
    float3 camPos = g_Const.ptConsts.camera.PosW;
    float3 toGlass = glassPosW - camPos;
    float dist = length(toGlass);
    if (dist <= 0.05f)
        return true;
    RayDesc pray;
    pray.Origin = camPos;
    pray.Direction = toGlass / dist;
    pray.TMin = 0.01f;
    pray.TMax = max(dist - 0.04f, 0.02f);
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> pq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> pq;
#endif
    pq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, pray);
    bool crossedPortal = false;
    while (pq.Proceed())
    {
        if (pq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint candRoute = RageRouteIndex(
                pq.CandidateInstanceContributionToHitGroupIndex(),
                pq.CandidateGeometryIndex());
            if ((t_RageRouting.Load(candRoute * 116u) & 0x1000u) != 0u)
            {
                crossedPortal = true;
                pq.Abort();
                break;
            }
        }
    }
    if (!crossedPortal)
        return true;
    bool hitCeil = false;
    return CamProbePointInSealedMloCanopy(glassPosW + V * 0.05f, hitCeil);
}

#endif // __RAGE_MLO_PROBE_COMMON_HLSLI__
