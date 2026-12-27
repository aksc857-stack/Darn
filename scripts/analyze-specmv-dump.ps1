# Forensic analyzer for Specular Motion Vector & HitT dumps produced by verify-specmv-motion.ps1.
param(
    [Parameter(Mandatory=$true)]
    [string]$WorkDir
)
$ErrorActionPreference = "Stop"

Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Collections.Generic;

public static class SpecMvAnalyzer {
    private static float HalfToFloat(ushort h) {
        int s = (h >> 15) & 1;
        int e = (h >> 10) & 31;
        int m = h & 1023;
        if (e == 0) {
            if (m == 0) return s != 0 ? -0.0f : 0.0f;
            float v = (float)(m * Math.Pow(2.0, -24));
            return s != 0 ? -v : v;
        }
        if (e == 31) return m == 0 ? (s != 0 ? float.NegativeInfinity : float.PositiveInfinity) : float.NaN;
        float val = (float)((1.0 + m / 1024.0) * Math.Pow(2.0, e - 15));
        return s != 0 ? -val : val;
    }

    public static string Analyze(string dumpDir, int w, int h, float mvScaleX, float mvScaleY) {
        string hitPath  = Path.Combine(dumpDir, "rtxpt_spec_hitt.bin");
        string smvPath  = Path.Combine(dumpDir, "rtxpt_spec_mv.bin");
        string pmvPath  = Path.Combine(dumpDir, "motion.bin");
        string nrPath   = Path.Combine(dumpDir, "rtxpt_normals_rough.bin");
        string depPath  = Path.Combine(dumpDir, "depth.bin");
        string rdepPath = Path.Combine(dumpDir, "rtxpt_depth.bin");
        if (!File.Exists(hitPath) || !File.Exists(smvPath) || !File.Exists(pmvPath) || !File.Exists(nrPath) || !File.Exists(depPath)) {
            return "MISSING_BINS in " + dumpDir;
        }

        int n = w * h;
        byte[] hitB  = File.ReadAllBytes(hitPath);
        byte[] smvB  = File.ReadAllBytes(smvPath);
        byte[] pmvB  = File.ReadAllBytes(pmvPath);
        byte[] nrB   = File.ReadAllBytes(nrPath);
        byte[] depB  = File.ReadAllBytes(depPath);
        byte[] rdepB = File.Exists(rdepPath) ? File.ReadAllBytes(rdepPath) : null;

        int smvBpp = smvB.Length / n; // 4 = RG16F, 8 = RG32F
        int pmvBpp = pmvB.Length / n; // 4 = RG16F, 8 = RG32F
        int depBpp = depB.Length / n; // 4 = R32F

        float[] hit  = new float[n];
        float[] smvx = new float[n];
        float[] smvy = new float[n];
        float[] pmvx = new float[n];
        float[] pmvy = new float[n];
        float[] nx   = new float[n];
        float[] ny   = new float[n];
        float[] nz   = new float[n];
        float[] rgh  = new float[n];
        float[] dep  = new float[n];
        float[] rdep = new float[n];

        for (int i = 0; i < n; i++) {
            hit[i] = HalfToFloat(BitConverter.ToUInt16(hitB, i * 2));
            if (smvBpp == 8) {
                smvx[i] = BitConverter.ToSingle(smvB, i * 8) * mvScaleX;
                smvy[i] = BitConverter.ToSingle(smvB, i * 8 + 4) * mvScaleY;
            } else {
                smvx[i] = HalfToFloat(BitConverter.ToUInt16(smvB, i * 4)) * mvScaleX;
                smvy[i] = HalfToFloat(BitConverter.ToUInt16(smvB, i * 4 + 2)) * mvScaleY;
            }
            if (pmvBpp == 8) {
                pmvx[i] = BitConverter.ToSingle(pmvB, i * 8) * mvScaleX;
                pmvy[i] = BitConverter.ToSingle(pmvB, i * 8 + 4) * mvScaleY;
            } else {
                pmvx[i] = HalfToFloat(BitConverter.ToUInt16(pmvB, i * 4)) * mvScaleX;
                pmvy[i] = HalfToFloat(BitConverter.ToUInt16(pmvB, i * 4 + 2)) * mvScaleY;
            }
            nx[i]  = HalfToFloat(BitConverter.ToUInt16(nrB, i * 8));
            ny[i]  = HalfToFloat(BitConverter.ToUInt16(nrB, i * 8 + 2));
            nz[i]  = HalfToFloat(BitConverter.ToUInt16(nrB, i * 8 + 4));
            rgh[i] = HalfToFloat(BitConverter.ToUInt16(nrB, i * 8 + 6));
            dep[i] = Math.Abs(BitConverter.ToSingle(depB, i * depBpp));
            rdep[i] = (rdepB != null) ? Math.Abs(BitConverter.ToSingle(rdepB, i * 4)) : dep[i];
        }

        long opaqueCnt = 0, glossyCnt = 0, glossyHitValid = 0, glossySky = 0, glossyParallax = 0;
        long semiCnt = 0, semiHitValid = 0, semiParallax = 0;
        long psrMismatch = 0;
        double sumPmvMag = 0, sumParallaxDiff = 0;
        List<float> coplanarJitters = new List<float>(200000);
        List<float> pmvJitters = new List<float>(200000);
        List<float> skyErrs = new List<float>(200000);
        List<float> shortHitErrs = new List<float>(200000);

        for (int y = 1; y < h - 1; y++) {
            for (int x = 1; x < w - 1; x++) {
                int i = y * w + x;
                float d = dep[i];
                if (!(d > 0.0f) || float.IsNaN(d)) {
                    float sdx = smvx[i] - pmvx[i];
                    float sdy = smvy[i] - pmvy[i];
                    float se = (float)Math.Sqrt(sdx * sdx + sdy * sdy);
                    if (!float.IsNaN(se) && se < 500.0f) skyErrs.Add(se);
                    continue;
                }
                opaqueCnt++;
                float pm = (float)Math.Sqrt(pmvx[i] * pmvx[i] + pmvy[i] * pmvy[i]);
                if (!float.IsNaN(pm) && !float.IsInfinity(pm)) sumPmvMag += pm;
                if (rdep[i] > 0.0f && Math.Abs(rdep[i] - d) > d * 0.02f) psrMismatch++;

                float r = rgh[i];
                if (r > 0.50f && hit[i] > 0.05f && hit[i] < 0.35f) {
                    float mdx = smvx[i] - pmvx[i];
                    float mdy = smvy[i] - pmvy[i];
                    float me = (float)Math.Sqrt(mdx * mdx + mdy * mdy);
                    if (!float.IsNaN(me) && me < 500.0f) shortHitErrs.Add(me);
                }
                if (r <= 0.45f) {
                    glossyCnt++;
                    float ht = hit[i];
                    if (!float.IsNaN(ht) && ht > 1e-3f && ht < 65000.0f) glossyHitValid++;
                    else if (!float.IsNaN(ht) && ht >= 65000.0f) glossySky++;

                    float dx = smvx[i] - pmvx[i];
                    float dy = smvy[i] - pmvy[i];
                    float pd = (float)Math.Sqrt(dx * dx + dy * dy);
                    if (!float.IsNaN(pd) && pd > 0.15f) {
                        glossyParallax++;
                        sumParallaxDiff += pd;
                    }
                    if (!float.IsNaN(ht) && ht > 0.05f && ht < 0.30f && !float.IsNaN(pd) && pd < 500.0f) {
                        shortHitErrs.Add(pd);
                    }
                    if (r > 0.15f) {
                        semiCnt++;
                        if (!float.IsNaN(ht) && ht > 1e-3f) semiHitValid++;
                        if (!float.IsNaN(pd) && pd > 0.15f) semiParallax++;
                    }

                    // Measure coplanar spatial jitter between (x,y) and (x+1,y)
                    int j = i + 1;
                    if (dep[j] > 0.0f && Math.Abs(dep[j] - d) < d * 0.01f && rgh[j] <= 0.45f) {
                        float ndot = nx[i] * nx[j] + ny[i] * ny[j] + nz[i] * nz[j];
                        if (ndot > 0.96f) {
                            float sjx = smvx[i] - smvx[j];
                            float sjy = smvy[i] - smvy[j];
                            float sj = (float)Math.Sqrt(sjx * sjx + sjy * sjy);
                            float pjx = pmvx[i] - pmvx[j];
                            float pjy = pmvy[i] - pmvy[j];
                            float pj = (float)Math.Sqrt(pjx * pjx + pjy * pjy);
                            if (!float.IsNaN(sj) && sj < 500.0f && !float.IsNaN(pj) && pj < 500.0f) {
                                coplanarJitters.Add(sj);
                                pmvJitters.Add(pj);
                            }
                        }
                    }
                }
            }
        }

        coplanarJitters.Sort();
        pmvJitters.Sort();
        float sjMean = 0, sjP95 = 0, sjP99 = 0, pjMean = 0;
        if (coplanarJitters.Count > 0) {
            double s = 0, ps = 0;
            for (int k = 0; k < coplanarJitters.Count; k++) { s += coplanarJitters[k]; ps += pmvJitters[k]; }
            sjMean = (float)(s / coplanarJitters.Count);
            pjMean = (float)(ps / pmvJitters.Count);
            sjP95  = coplanarJitters[(int)(coplanarJitters.Count * 0.95)];
            sjP99  = coplanarJitters[(int)(coplanarJitters.Count * 0.99)];
        }

        double gHitPct   = glossyCnt > 0 ? 100.0 * (glossyHitValid + glossySky) / glossyCnt : 0;
        double gParPct   = glossyCnt > 0 ? 100.0 * glossyParallax / glossyCnt : 0;
        double sHitPct   = semiCnt > 0 ? 100.0 * semiHitValid / semiCnt : 0;
        double sParPct   = semiCnt > 0 ? 100.0 * semiParallax / semiCnt : 0;
        double avgPmv    = opaqueCnt > 0 ? sumPmvMag / opaqueCnt : 0;
        double avgParPx  = glossyParallax > 0 ? sumParallaxDiff / glossyParallax : 0;

        skyErrs.Sort();
        shortHitErrs.Sort();
        float skyP50 = skyErrs.Count > 0 ? skyErrs[skyErrs.Count / 2] : 0;
        float skyP95 = skyErrs.Count > 0 ? skyErrs[(int)(skyErrs.Count * 0.95)] : 0;
        float shP50  = shortHitErrs.Count > 0 ? shortHitErrs[shortHitErrs.Count / 2] : 0;
        float shP95  = shortHitErrs.Count > 0 ? shortHitErrs[(int)(shortHitErrs.Count * 0.95)] : 0;

        return string.Format(
            "fmt={0} avgCamMV={1:F2}px | glossy(r<=0.45)={2} hitValid={3:F1}% (sky={4}) parallax={5:F1}% (avgDelta={6:F2}px) | semigloss(0.15..0.45)={7} hitValid={8:F1}% parallax={9:F1}% | coplanarJitter: specMV mean={10:F3}px p95={11:F3}px p99={12:F3}px (vs primMV mean={13:F3}px) | syncErr: skyP50={15:F2}px skyP95={16:F2}px shortHitP50={17:F2}px shortHitP95={18:F2}px | psrDepthMismatch={14}",
            smvBpp == 8 ? "RG32F" : "RG16F", avgPmv, glossyCnt, gHitPct, glossySky, gParPct, avgParPx,
            semiCnt, sHitPct, sParPct, sjMean, sjP95, sjP99, pjMean, psrMismatch,
            skyP50, skyP95, shP50, shP95
        );
    }
}
"@

foreach ($sub in @("dump_neeat_motion", "dump_bal_motion")) {
    $d = Join-Path $WorkDir $sub
    $metaPath = Join-Path $d "meta.json"
    if (Test-Path $metaPath) {
        $meta = Get-Content -Raw $metaPath | ConvertFrom-Json
        $w = [int]$meta.render[0]
        $h = [int]$meta.render[1]
        $msx = [float]$meta.mvec_scale[0]
        $msy = [float]$meta.mvec_scale[1]
        $res = [SpecMvAnalyzer]::Analyze($d, $w, $h, $msx, $msy)
        Write-Host ("[{0}] {1}" -f $sub, $res)
    }
}

foreach ($pf in @("prof_neeat.json", "prof_bal.json", "prof_stock.json")) {
    $pp = Join-Path $WorkDir $pf
    if (Test-Path $pp) {
        $p = Get-Content -Raw $pp | ConvertFrom-Json
        $interesting = $p.passes | Where-Object { $_.name -match "Stage3OpaqueOut|FinalizeRrGuides|PathTracerFill|DenoiseSpecHitT|WaterRefl|GlassRefl|PrimaryVBuffer" }
        Write-Host ("--- GPU Pass Profile: {0} ---" -f $pf)
        foreach ($row in $interesting) {
            Write-Host ("  {0,-42} mean={1,6:F3}ms p95={2,6:F3}ms" -f $row.name, $row.mean_ms, $row.p95_ms)
        }
    }
}
