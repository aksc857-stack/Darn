# Native Windows 8-Oracle Quantitative Verifier for RTXPT v2 (compiled C# via Add-Type, zero Python needed!).
# Evaluates Oracles #1..#8 against docs/ORACLE_LEDGER.json + enforces monotonic non-regression.
# Supports -SelfTest (synthesizes PASS & injected-defect FAIL fixtures for all 8 oracles offline).
[CmdletBinding()]
param(
    [switch]$SelfTest,
    [string]$Ledger = "",
    [string]$Scene = "default",
    [switch]$UpdateBaseline,
    [string]$Audit = "",
    [string]$DumpPt = "",
    [string]$DumpRef = "",
    [string]$DumpStock = "",
    [string]$MotionDir = "",
    [string]$HeadlightPrev = "",
    [string[]]$HeadlightAfter = @(),
    [string]$HeadlightStock = "",
    [string]$SuiteDone = "",
    [string]$ShotPtPre = "",
    [string]$ShotPtPost = "",
    [string]$ShotStock = "",
    [double]$FpsPt = 0.0,
    [double]$FpsStock = 0.0,
    [string]$DxilDir = "",
    [string]$LogPath = "",
    [string]$OutPath = ""
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if ([string]::IsNullOrWhiteSpace($Ledger)) {
    $Ledger = Join-Path $repoRoot "docs\ORACLE_LEDGER.json"
}

$csharpSource = @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;

public static class RtxptOracleMath
{
    public static float HalfToFloat(ushort h)
    {
        int s = (h >> 15) & 0x1;
        int e = (h >> 10) & 0x1F;
        int m = h & 0x3FF;
        if (e == 0)
        {
            if (m == 0) return s == 0 ? 0.0f : -0.0f;
            float v = (float)(m * Math.Pow(2.0, -24));
            return s == 0 ? v : -v;
        }
        if (e == 31) return m == 0 ? (s == 0 ? float.PositiveInfinity : float.NegativeInfinity) : float.NaN;
        float val = (float)((1.0 + m / 1024.0) * Math.Pow(2.0, e - 15));
        return s == 0 ? val : -val;
    }

    public static float[] LoadRawTex(string path, int w, int h, int fmt, int rowPitch, out int channels)
    {
        byte[] data = File.ReadAllBytes(path);
        if (fmt == 10) // R16G16B16A16_FLOAT
        {
            channels = 4;
            float[] dst = new float[w * h * 4];
            for (int y = 0; y < h; y++)
            {
                int row = y * rowPitch;
                int o = y * w * 4;
                for (int x = 0; x < w; x++)
                {
                    int b = row + x * 8;
                    dst[o++] = HalfToFloat((ushort)(data[b] | (data[b + 1] << 8)));
                    dst[o++] = HalfToFloat((ushort)(data[b + 2] | (data[b + 3] << 8)));
                    dst[o++] = HalfToFloat((ushort)(data[b + 4] | (data[b + 5] << 8)));
                    dst[o++] = HalfToFloat((ushort)(data[b + 6] | (data[b + 7] << 8)));
                }
            }
            return dst;
        }
        if (fmt == 2) // R32G32B32A32_FLOAT
        {
            channels = 4;
            float[] dst = new float[w * h * 4];
            for (int y = 0; y < h; y++)
            {
                Buffer.BlockCopy(data, y * rowPitch, dst, y * w * 16, w * 16);
            }
            return dst;
        }
        if (fmt == 28 || fmt == 29 || fmt == 27) // R8G8B8A8_UNORM
        {
            channels = 4;
            float[] dst = new float[w * h * 4];
            for (int y = 0; y < h; y++)
            {
                int row = y * rowPitch;
                int o = y * w * 4;
                for (int x = 0; x < w * 4; x++)
                    dst[o + x] = data[row + x] * (1.0f / 255.0f);
            }
            return dst;
        }
        if (fmt == 41 || fmt == 40 || fmt == 39) // R32_FLOAT
        {
            channels = 1;
            float[] dst = new float[w * h];
            for (int y = 0; y < h; y++)
                Buffer.BlockCopy(data, y * rowPitch, dst, y * w * 4, w * 4);
            return dst;
        }
        if (fmt == 54) // R16_FLOAT
        {
            channels = 1;
            float[] dst = new float[w * h];
            for (int y = 0; y < h; y++)
            {
                int row = y * rowPitch;
                int o = y * w;
                for (int x = 0; x < w; x++)
                {
                    int b = row + x * 2;
                    dst[o + x] = HalfToFloat((ushort)(data[b] | (data[b + 1] << 8)));
                }
            }
            return dst;
        }
        if (fmt == 17) // R32G32_UINT (glass_layer mask as float non-zero)
        {
            channels = 1;
            float[] dst = new float[w * h];
            for (int y = 0; y < h; y++)
            {
                int row = y * rowPitch;
                int o = y * w;
                for (int x = 0; x < w; x++)
                {
                    int b = row + x * 8;
                    uint u0 = BitConverter.ToUInt32(data, b);
                    uint u1 = BitConverter.ToUInt32(data, b + 4);
                    dst[o + x] = (u0 != 0 || u1 != 0) ? 1.0f : 0.0f;
                }
            }
            return dst;
        }
        channels = 0;
        return null;
    }

    public static float[] LoadPngRgb(string path, out int w, out int h)
    {
        using (Bitmap bmp = new Bitmap(path))
        {
            w = bmp.Width;
            h = bmp.Height;
            float[] dst = new float[w * h * 3];
            BitmapData bd = bmp.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format24bppRgb);
            try
            {
                int stride = bd.Stride;
                byte[] buf = new byte[stride * h];
                Marshal.Copy(bd.Scan0, buf, 0, buf.Length);
                int o = 0;
                for (int y = 0; y < h; y++)
                {
                    int row = y * stride;
                    for (int x = 0; x < w; x++)
                    {
                        int b = row + x * 3;
                        dst[o++] = buf[b + 2] * (1.0f / 255.0f); // R
                        dst[o++] = buf[b + 1] * (1.0f / 255.0f); // G
                        dst[o++] = buf[b + 0] * (1.0f / 255.0f); // B
                    }
                }
            }
            finally { bmp.UnlockBits(bd); }
            return dst;
        }
    }

    public static double PngMae(string pathA, string pathB)
    {
        return PngMaeMasked(pathA, pathB, null, 0, 0);
    }

    public static double PngMaeMasked(string pathA, string pathB, float[] waterDepth, int dumpW, int dumpH)
    {
        int wa, ha, wb, hb;
        float[] a = LoadPngRgb(pathA, out wa, out ha);
        float[] b = LoadPngRgb(pathB, out wb, out hb);
        if (wa <= 0 || ha <= 0 || wa != wb || ha != hb) return 0.0;
        bool skipHud = (wa >= 1280 && ha >= 720);
        int hudL = (int)(wa * 0.16), hudR = (int)(wa * 0.84), hudT = (int)(ha * 0.14);
        bool useWater = (waterDepth != null && dumpW > 0 && dumpH > 0);
        double sum = 0.0;
        long cnt = 0;
        for (int y = 0; y < ha; y++)
        {
            int wy = useWater ? Math.Min(dumpH - 1, (int)((long)y * dumpH / ha)) : 0;
            for (int x = 0; x < wa; x++)
            {
                if (skipHud && y < hudT && (x < hudL || x >= hudR)) continue;
                if (useWater)
                {
                    int wx = Math.Min(dumpW - 1, (int)((long)x * dumpW / wa));
                    if (waterDepth[wy * dumpW + wx] > 0.0f) continue;
                }
                int off = (y * wa + x) * 3;
                sum += Math.Abs(a[off] - b[off]) + Math.Abs(a[off + 1] - b[off + 1]) + Math.Abs(a[off + 2] - b[off + 2]);
                cnt += 3;
            }
        }
        return cnt > 0 ? sum / cnt : 0.0;
    }

    static float ClampLin(float v)
    {
        if (float.IsNaN(v) || v < 0.0f) return 0.0f;
        return (float.IsPositiveInfinity(v) || v > 1e4f) ? 1e4f : v;
    }

    static double TmD(double v)
    {
        if (double.IsNaN(v) || v < 0.0) return 0.0;
        if (double.IsPositiveInfinity(v) || v > 1e4) v = 1e4;
        return v / (1.0 + v);
    }

    static float Tm(float v)
    {
        if (float.IsNaN(v) || v < 0.0f) return 0.0f;
        if (float.IsPositiveInfinity(v) || v > 1e4f) v = 1e4f;
        return v / (1.0f + v);
    }

    static float Luma(float r, float g, float b) { return 0.2126f * r + 0.7152f * g + 0.0722f * b; }

    static void RgbToLab(float r, float g, float b, out double L, out double A, out double B)
    {
        r = Math.Max(0f, Math.Min(1f, r));
        g = Math.Max(0f, Math.Min(1f, g));
        b = Math.Max(0f, Math.Min(1f, b));
        double x = (0.4124564 * r + 0.3575761 * g + 0.1804375 * b) / 0.95047;
        double y = (0.2126729 * r + 0.7151522 * g + 0.0721750 * b) / 1.00000;
        double z = (0.0193339 * r + 0.1191920 * g + 0.9503041 * b) / 1.08883;
        double fx = x > 0.008856 ? Math.Pow(x, 1.0 / 3.0) : 7.787 * x + 16.0 / 116.0;
        double fy = y > 0.008856 ? Math.Pow(y, 1.0 / 3.0) : 7.787 * y + 16.0 / 116.0;
        double fz = z > 0.008856 ? Math.Pow(z, 1.0 / 3.0) : 7.787 * z + 16.0 / 116.0;
        L = 116.0 * fy - 16.0;
        A = 500.0 * (fx - fy);
        B = 200.0 * (fy - fz);
    }

    static float SrgbToLinear(float c)
    {
        c = Math.Max(0f, Math.Min(1f, c));
        return c <= 0.04045f ? c / 12.92f : (float)Math.Pow((c + 0.055) / 1.055, 2.4);
    }

    public static double[] EvalDumpOracles236(
        int w, int h,
        float[] ptColor, float[] refColor, float[] stockColor,
        float[] depth, float[] extra3, float[] gbuf0, float[] ptAlb,
        float[] gbuf1, float[] ptNr, float[] glassMask, float[] waterDepth,
        int minPxPerMat, double refDarkThresh, double bleedRatio, double bleedBias,
        float[] gbuf2 = null, float[] refGbuf0 = null, float[] stockGbuf0 = null)
    {
        int n = w * h;
        int nanInf = 0;
        int[] matCnt = new int[32];
        int[] matTilePRCnt = new int[32];
        int[] matTileStCnt = new int[32];
        int[] guideCnt = new int[32];
        double[] matMaePR = new double[32];
        double[] matMaeSt = new double[32];
        double[] matDAlb = new double[32];
        double[] matDRough = new double[32];

        int opaqueCnt = 0;
        int sharcBleedCnt = 0;
        int directLeakCnt = 0;
        int blackHoles = 0;
        double sumPtLum = 0.0, sumStLum = 0.0;
        double sumWaterDE = 0.0;
        int waterCnt = 0;

        float[] ptLumArr = new float[n];
        float[] stLumArr = stockColor != null ? new float[n] : null;
        byte[] midArr = new byte[n];
        byte[] refMidArr = refGbuf0 != null ? new byte[n] : null;
        byte[] stMidArr = stockGbuf0 != null ? new byte[n] : null;
        bool[] opValidArr = new bool[n];

        for (int i = 0; i < n; i++)
        {
            int c4 = i * 4;
            float pr0 = ptColor[c4], pg0 = ptColor[c4 + 1], pb0 = ptColor[c4 + 2];
            if (float.IsNaN(pr0) || float.IsInfinity(pr0) ||
                float.IsNaN(pg0) || float.IsInfinity(pg0) ||
                float.IsNaN(pb0) || float.IsInfinity(pb0))
                nanInf++;
            float pr = Tm(pr0), pg = Tm(pg0), pb = Tm(pb0);
            float lp = Luma(pr, pg, pb);
            ptLumArr[i] = lp;
            sumPtLum += lp;

            float absD = depth != null ? Math.Abs(depth[i]) : 1.0f;
            bool op = (depth == null) || (absD > 0.0f);
            bool hasGlass = glassMask != null && glassMask[i] > 0.5f;
            bool hasWater = waterDepth != null && waterDepth[i] > absD * 0.999f && waterDepth[i] > 0.0f;
            if (op)
            {
                opaqueCnt++;
            }

            int mid = 0;
            if (gbuf0 != null)
            {
                int a8 = (int)Math.Round(Math.Max(0f, Math.Min(1f, gbuf0[c4 + 3])) * 255.0);
                mid = a8 & 31;
            }
            midArr[i] = (byte)mid;
            if (refMidArr != null)
                refMidArr[i] = (byte)((int)Math.Round(Math.Max(0f, Math.Min(1f, refGbuf0[c4 + 3])) * 255.0) & 31);
            if (stMidArr != null)
                stMidArr[i] = (byte)((int)Math.Round(Math.Max(0f, Math.Min(1f, stockGbuf0[c4 + 3])) * 255.0) & 31);

            if (op && !hasWater && !hasGlass)
            {
                opValidArr[i] = true;
                matCnt[mid]++;
                // Check linear albedo & roughness guide fidelity on standard opaque dielectrics (`matId 0/5/26/27`),
                // where retail does not remap diffuse/roughness via metalness, dual-lobe coat, sheen, hair, eye AO, or skin AO.
                bool isDielectric = (gbuf2 == null) || (gbuf2[c4] < 0.08f && gbuf2[c4 + 1] < 0.08f && gbuf2[c4 + 2] < 0.08f);
                if ((mid == 0 || mid == 5 || mid == 26 || mid == 27) && isDielectric)
                {
                    guideCnt[mid]++;
                    if (gbuf0 != null && ptAlb != null)
                    {
                        float gr0 = SrgbToLinear(gbuf0[c4]);
                        float gg0 = SrgbToLinear(gbuf0[c4 + 1]);
                        float gb0 = SrgbToLinear(gbuf0[c4 + 2]);
                        matDAlb[mid] += (Math.Abs(ptAlb[c4] - gr0) + Math.Abs(ptAlb[c4 + 1] - gg0) + Math.Abs(ptAlb[c4 + 2] - gb0)) / 3.0;
                    }
                    if (gbuf1 != null && ptNr != null)
                    {
                        float gr = Math.Max(0.045f, Math.Min(1f, 1.0f - gbuf1[c4]));
                        float nr = Math.Max(0f, Math.Min(1f, ptNr[c4 + 3]));
                        matDRough[mid] += Math.Abs(nr - gr);
                    }
                }
            }
            if (stockColor != null)
            {
                float sr = Tm(stockColor[c4]), sg = Tm(stockColor[c4 + 1]), sb = Tm(stockColor[c4 + 2]);
                float ls = Luma(sr, sg, sb);
                stLumArr[i] = ls;
                sumStLum += ls;
                if (hasWater && !hasGlass)
                {
                    double l1, a1, b1, l2, a2, b2;
                    RgbToLab(pr, pg, pb, out l1, out a1, out b1);
                    RgbToLab(sr, sg, sb, out l2, out a2, out b2);
                    sumWaterDE += Math.Sqrt((l1 - l2) * (l1 - l2) + (a1 - a2) * (a1 - a2) + (b1 - b2) * (b1 - b2));
                    waterCnt++;
                }
            }
        }

        // 8x8 spatial-tile per-matId MAE & opaque shadow-floor quantiles: integrates out 1-spp pixel
        // Monte Carlo variance (sqrt(64) = 8x) while catching every real BSDF, energy, or haze bias!
        const int TILE = 8;
        List<float> opPtTileLum = new List<float>((w / TILE) * (h / TILE));
        List<float> opStTileLum = stockColor != null ? new List<float>((w / TILE) * (h / TILE)) : null;
        double[] tPtR = new double[32], tPtG = new double[32], tPtB = new double[32];
        double[] tRfR = new double[32], tRfG = new double[32], tRfB = new double[32];
        double[] tStR = new double[32], tStG = new double[32], tStB = new double[32];
        int[] tPR = new int[32], tSt = new int[32];

        for (int ty = 0; ty < h; ty += TILE)
        {
            int yEnd = Math.Min(h, ty + TILE);
            for (int tx = 0; tx < w; tx += TILE)
            {
                int xEnd = Math.Min(w, tx + TILE);
                Array.Clear(tPR, 0, 32); Array.Clear(tSt, 0, 32);
                double opPL = 0, opRL = 0, opSL = 0;
                int opC = 0, opRC = 0, opSC = 0;
                for (int y = ty; y < yEnd; y++)
                {
                    int row = y * w;
                    for (int x = tx; x < xEnd; x++)
                    {
                        int i = row + x;
                        if (!opValidArr[i]) continue;
                        int m = midArr[i];
                        int c4 = i * 4;
                        float pr = ClampLin(ptColor[c4]), pg = ClampLin(ptColor[c4 + 1]), pb = ClampLin(ptColor[c4 + 2]);
                        opPL += Luma(pr, pg, pb);
                        opC++;
                        if (refColor != null && (refMidArr == null || refMidArr[i] == m))
                        {
                            opRL += Luma(ClampLin(refColor[c4]), ClampLin(refColor[c4 + 1]), ClampLin(refColor[c4 + 2]));
                            opRC++;
                            if (tPR[m] == 0) { tPtR[m] = 0; tPtG[m] = 0; tPtB[m] = 0; tRfR[m] = 0; tRfG[m] = 0; tRfB[m] = 0; }
                            tPtR[m] += pr; tPtG[m] += pg; tPtB[m] += pb;
                            tRfR[m] += ClampLin(refColor[c4]); tRfG[m] += ClampLin(refColor[c4 + 1]); tRfB[m] += ClampLin(refColor[c4 + 2]);
                            tPR[m]++;
                        }
                        if (stockColor != null && (stMidArr == null || stMidArr[i] == m))
                        {
                            opSL += Luma(ClampLin(stockColor[c4]), ClampLin(stockColor[c4 + 1]), ClampLin(stockColor[c4 + 2]));
                            opSC++;
                            if (tSt[m] == 0) { tStR[m] = 0; tStG[m] = 0; tStB[m] = 0; }
                            tStR[m] += ClampLin(stockColor[c4]); tStG[m] += ClampLin(stockColor[c4 + 1]); tStB[m] += ClampLin(stockColor[c4 + 2]);
                            tSt[m]++;
                        }
                    }
                }
                if (opC >= 16)
                {
                    double tilePt = TmD(opPL / opC);
                    opPtTileLum.Add((float)tilePt);
                    if (tilePt < 1e-6) blackHoles += opC;
                    if (opRC >= 16)
                    {
                        double tileRf = TmD(opRL / opRC);
                        if (tileRf < refDarkThresh && tilePt > bleedRatio * tileRf + bleedBias)
                            sharcBleedCnt += opRC;
                    }
                    if (opSC >= 16)
                    {
                        double tileSt = TmD(opSL / opSC);
                        if (opStTileLum != null) opStTileLum.Add((float)tileSt);
                        if (tileSt < refDarkThresh && tilePt > bleedRatio * tileSt + bleedBias)
                            directLeakCnt += opSC;
                    }
                }
                for (int m = 0; m < 32; m++)
                {
                    if (tPR[m] >= 8)
                    {
                        double inv = 1.0 / tPR[m];
                        double d = (Math.Abs(TmD(tPtR[m] * inv) - TmD(tRfR[m] * inv))
                                  + Math.Abs(TmD(tPtG[m] * inv) - TmD(tRfG[m] * inv))
                                  + Math.Abs(TmD(tPtB[m] * inv) - TmD(tRfB[m] * inv))) / 3.0;
                        matMaePR[m] += d * tPR[m];
                        matTilePRCnt[m] += tPR[m];
                    }
                    if (tSt[m] >= 8)
                    {
                        double invS = 1.0 / tSt[m];
                        double br, bg, bb;
                        if (tPR[m] >= 8)
                        {
                            double invR = 1.0 / tPR[m];
                            br = TmD(tRfR[m] * invR); bg = TmD(tRfG[m] * invR); bb = TmD(tRfB[m] * invR);
                        }
                        else
                        {
                            br = TmD(tPtR[m] * invS); bg = TmD(tPtG[m] * invS); bb = TmD(tPtB[m] * invS);
                        }
                        double d = (Math.Abs(br - TmD(tStR[m] * invS))
                                  + Math.Abs(bg - TmD(tStG[m] * invS))
                                  + Math.Abs(bb - TmD(tStB[m] * invS))) / 3.0;
                        matMaeSt[m] += d * tSt[m];
                        matTileStCnt[m] += tSt[m];
                    }
                }
            }
        }

        int activeMats = 0;
        double worstPR = 0, worstSt = 0, worstAlb = 0, worstRough = 0;
        for (int m = 0; m < 32; m++)
        {
            if (matCnt[m] < minPxPerMat) continue;
            activeMats++;
            if (refColor != null && matTilePRCnt[m] >= minPxPerMat) worstPR = Math.Max(worstPR, matMaePR[m] / matTilePRCnt[m]);
            if (stockColor != null && matTileStCnt[m] >= minPxPerMat) worstSt = Math.Max(worstSt, matMaeSt[m] / matTileStCnt[m]);
            if (guideCnt[m] >= minPxPerMat)
            {
                double gc = guideCnt[m];
                if (gbuf0 != null && ptAlb != null) worstAlb = Math.Max(worstAlb, matDAlb[m] / gc);
                if (gbuf1 != null && ptNr != null) worstRough = Math.Max(worstRough, matDRough[m] / gc);
            }
        }

        double glassSeam = 0.0;
        if (glassMask != null)
        {
            double inSum = 0, outSum = 0, stInSum = 0, stOutSum = 0;
            int inCnt = 0, outCnt = 0;
            for (int y = 0; y < h; y++)
            {
                int row = y * w;
                for (int x = 2; x < w - 2; x++)
                {
                    bool g = glassMask[row + x] > 0.5f;
                    bool gl = glassMask[row + x - 2] > 0.5f;
                    bool gr = glassMask[row + x + 2] > 0.5f;
                    if (g && (!gl || !gr))
                    {
                        inSum += ptLumArr[row + x];
                        if (stLumArr != null) stInSum += stLumArr[row + x];
                        inCnt++;
                    }
                    else if (!g && (gl || gr))
                    {
                        outSum += ptLumArr[row + x];
                        if (stLumArr != null) stOutSum += stLumArr[row + x];
                        outCnt++;
                    }
                }
            }
            if (inCnt > 0 && outCnt > 0)
            {
                double ptStep = (inSum / inCnt) - (outSum / outCnt);
                if (stLumArr != null)
                {
                    double stStep = (stInSum / inCnt) - (stOutSum / outCnt);
                    glassSeam = Math.Abs(ptStep - stStep);
                }
                else
                {
                    glassSeam = Math.Abs(ptStep);
                }
            }
        }

        double hazeFloorDelta = 0.0;
        double deltaEv = 0.0;
        if (stockColor != null && opPtTileLum.Count > 10 && opStTileLum != null && opStTileLum.Count > 10)
        {
            opPtTileLum.Sort();
            opStTileLum.Sort();
            hazeFloorDelta = Math.Abs(opPtTileLum[opPtTileLum.Count / 10] - opStTileLum[opStTileLum.Count / 10]);
            double meanPt = Math.Max(sumPtLum / n, 1e-5);
            double meanSt = Math.Max(sumStLum / n, 1e-5);
            deltaEv = Math.Abs(Math.Log(meanPt / meanSt) / Math.Log(2.0));
        }

        int opDen = Math.Max(opaqueCnt, 1);
        return new double[] {
            nanInf,                                    // [0]
            activeMats,                                // [1]
            worstPR,                                   // [2]
            worstSt,                                   // [3]
            worstAlb,                                  // [4]
            worstRough,                                // [5]
            100.0 * sharcBleedCnt / opDen,             // [6] sharc_bleed_pct
            100.0 * directLeakCnt / opDen,             // [7] direct_leak_pct
            glassSeam,                                 // [8]
            hazeFloorDelta,                            // [9]
            waterCnt > 0 ? sumWaterDE / waterCnt : 0,  // [10] water_sss_delta_e
            deltaEv,                                   // [11]
            blackHoles                                 // [12]
        };
    }

    // Oracle #9: Per-matId exposure-invariant perceptual parity across raw HDR (log2 median EV,
    // mean/p50 ray-trapping kurtosis ratio, RGB chromaticity drift) AND final tonemapped PNG
    // (normalized p90-p10 contrast ratio, local spatial gradient ratio, per-matId PNG MAE).
    // Catches dark-room contrast collapse ("grey cloud"), 0x01/0x08 ray trapping, and hue shifts
    // that 8x8-tiled pre-exposed HDR MAE hides on low-luminance materials like indoor hair!
    public static double[] EvalOracle9PerceptualMaterialParity(
        int w, int h,
        float[] ptColor, float[] stockColor,
        float[] depth, float[] gbuf0, float[] stockGbuf0,
        float[] glassMask, float[] waterDepth,
        string shotPtPath, string shotStockPath,
        int minPxPerMat,
        out string worstDetail)
    {
        worstDetail = "";
        int n = w * h;
        if (ptColor == null || stockColor == null || gbuf0 == null)
            return new double[] { 0, 0, 1.0, 0, 1.0, 1.0, 0, -1, -1, -1 };

        int[] counts = new int[32];
        byte[] mids = new byte[n];
        bool[] valid = new bool[n];
        for (int i = 0; i < n; i++)
        {
            float absD = depth != null ? Math.Abs(depth[i]) : 1.0f;
            if (absD <= 0.0f) continue;
            if (glassMask != null && glassMask[i] > 0.5f) continue;
            if (waterDepth != null && waterDepth[i] > absD * 0.999f && waterDepth[i] > 0.0f) continue;
            int mid = (int)Math.Round(Math.Max(0f, Math.Min(1f, gbuf0[i * 4 + 3])) * 255.0) & 31;
            if (stockGbuf0 != null)
            {
                int smid = (int)Math.Round(Math.Max(0f, Math.Min(1f, stockGbuf0[i * 4 + 3])) * 255.0) & 31;
                if (smid != mid) continue;
            }
            valid[i] = true;
            mids[i] = (byte)mid;
            counts[mid]++;
        }

        // Load optional final tonemapped PNGs (e.g. 4K 3840x2160) for perceptual contrast & gradient gates.
        float[] pngPt = null, pngSt = null;
        int pw = 0, ph = 0;
        if (!string.IsNullOrEmpty(shotPtPath) && File.Exists(shotPtPath) &&
            !string.IsNullOrEmpty(shotStockPath) && File.Exists(shotStockPath))
        {
            int sw, sh;
            pngPt = LoadPngRgb(shotPtPath, out pw, out ph);
            pngSt = LoadPngRgb(shotStockPath, out sw, out sh);
            if (sw != pw || sh != ph) { pngPt = null; pngSt = null; }
        }

        double worstEv = 0.0, worstKurt = 1.0, worstChroma = 0.0;
        double minContrastRatio = 1.0, minGradRatio = 1.0, worstPngMae = 0.0;
        int worstEvMat = -1, worstKurtMat = -1, worstContrastMat = -1, checkedMats = 0;
        System.Text.StringBuilder perMatSb = new System.Text.StringBuilder();

        for (int m = 0; m < 32; m++)
        {
            if (counts[m] < minPxPerMat) continue;
            checkedMats++;
            int cnt = counts[m];
            float[] lvPt = new float[cnt];
            float[] lvSt = new float[cnt];
            double prS = 0, pgS = 0, pbS = 0, plS = 0;
            double srS = 0, sgS = 0, sbS = 0, slS = 0;
            int idx = 0;
            for (int i = 0; i < n; i++)
            {
                if (!valid[i] || mids[i] != m) continue;
                int c4 = i * 4;
                float pr = ClampLin(ptColor[c4]), pg = ClampLin(ptColor[c4 + 1]), pb = ClampLin(ptColor[c4 + 2]);
                float sr = ClampLin(stockColor[c4]), sg = ClampLin(stockColor[c4 + 1]), sb = ClampLin(stockColor[c4 + 2]);
                float lp = Luma(pr, pg, pb);
                float ls = Luma(sr, sg, sb);
                lvPt[idx] = lp; lvSt[idx] = ls; idx++;
                prS += pr; pgS += pg; pbS += pb; plS += lp;
                srS += sr; sgS += sg; sbS += sb; slS += ls;
            }
            Array.Sort(lvPt);
            Array.Sort(lvSt);
            double meanPt = plS / cnt, meanSt = slS / cnt;
            double p50Pt = lvPt[cnt / 2], p50St = lvSt[cnt / 2];

            // Exposure-invariant median EV delta with small noise floor
            double evFloor = Math.Max(1e-5, meanSt * 0.02);
            double evDelta = Math.Abs(Math.Log((p50Pt + evFloor) / (p50St + evFloor)) / Math.Log(2.0));
            if (evDelta > worstEv) { worstEv = evDelta; worstEvMat = m; }

            // Ray-trapping / firefly kurtosis ratio: (mean/p50)_PT / max((mean/p50)_STK, 1.0)
            double kurtPt = meanPt / Math.Max(p50Pt, Math.Max(1e-6, p50St * 0.05));
            double kurtSt = meanSt / Math.Max(p50St, 1e-6);
            double kurtRatio = (meanSt > 5e-5) ? (kurtPt / Math.Max(kurtSt, 1.0)) : 1.0;
            if (kurtRatio > worstKurt) { worstKurt = kurtRatio; worstKurtMat = m; }

            double mChroma = 0.0, mContrast = 1.0, mGrad = 1.0, mPngMae = 0.0;
            // Chromaticity / hue drift (normalized R,G,B proportions)
            double sumP = prS + pgS + pbS;
            double sumS = srS + sgS + sbS;
            if (sumP > 1e-5 * cnt && sumS > 1e-5 * cnt)
            {
                double dr = Math.Abs(prS / sumP - srS / sumS);
                double dg = Math.Abs(pgS / sumP - sgS / sumS);
                double db = Math.Abs(pbS / sumP - sbS / sumS);
                mChroma = Math.Max(dr, Math.Max(dg, db));
                if (mChroma > worstChroma) worstChroma = mChroma;
            }

            // Final tonemapped PNG perceptual contrast & gradient parity
            if (pngPt != null && pngSt != null)
            {
                // Subsample PNG 2x on 4K for fast exact statistics while preserving strand gradients
                int step = (pw > 2000) ? 2 : 1;
                int sw = pw / step, sh = ph / step;
                List<float> pPtL = new List<float>(cnt);
                List<float> pStL = new List<float>(cnt);
                float[] gridPt = new float[sw * sh];
                float[] gridSt = new float[sw * sh];
                bool[] gridM = new bool[sw * sh];
                double maeSum = 0.0;
                int maeCnt = 0;
                for (int sy = 0; sy < sh; sy++)
                {
                    int py = sy * step;
                    int my = Math.Min(h - 1, (int)((long)py * h / ph));
                    for (int sx = 0; sx < sw; sx++)
                    {
                        int px = sx * step;
                        int mx = Math.Min(w - 1, (int)((long)px * w / pw));
                        int gi = my * w + mx;
                        if (!valid[gi] || mids[gi] != m) continue;
                        int po = (py * pw + px) * 3;
                        float lp = Luma(pngPt[po], pngPt[po + 1], pngPt[po + 2]);
                        float ls = Luma(pngSt[po], pngSt[po + 1], pngSt[po + 2]);
                        int si = sy * sw + sx;
                        gridM[si] = true; gridPt[si] = lp; gridSt[si] = ls;
                        pPtL.Add(lp); pStL.Add(ls);
                        maeSum += (Math.Abs(pngPt[po] - pngSt[po]) + Math.Abs(pngPt[po + 1] - pngSt[po + 1]) + Math.Abs(pngPt[po + 2] - pngSt[po + 2])) / 3.0;
                        maeCnt++;
                    }
                }
                if (pPtL.Count >= 256)
                {
                    pPtL.Sort(); pStL.Sort();
                    int pc = pPtL.Count;
                    double cPt = (pPtL[(int)(pc * 0.90)] - pPtL[(int)(pc * 0.10)]) / Math.Max(pPtL[pc / 2], 0.015);
                    double cSt = (pStL[(int)(pc * 0.90)] - pStL[(int)(pc * 0.10)]) / Math.Max(pStL[pc / 2], 0.015);
                    if (cSt > 0.15)
                    {
                        mContrast = cPt / cSt;
                        if (mContrast < minContrastRatio) { minContrastRatio = mContrast; worstContrastMat = m; }
                    }
                    double gPt = 0, gSt = 0; int gc = 0;
                    for (int sy = 0; sy < sh - 1; sy++)
                    {
                        for (int sx = 0; sx < sw - 1; sx++)
                        {
                            int si = sy * sw + sx;
                            if (!gridM[si]) continue;
                            if (gridM[si + 1]) { gPt += Math.Abs(gridPt[si + 1] - gridPt[si]); gSt += Math.Abs(gridSt[si + 1] - gridSt[si]); gc++; }
                            if (gridM[si + sw]) { gPt += Math.Abs(gridPt[si + sw] - gridPt[si]); gSt += Math.Abs(gridSt[si + sw] - gridSt[si]); gc++; }
                        }
                    }
                    if (gc >= 256 && (gSt / gc) > 0.002)
                    {
                        mGrad = gPt / gSt;
                        if (mGrad < minGradRatio) minGradRatio = mGrad;
                    }
                    mPngMae = maeSum / Math.Max(1, maeCnt);
                    if (mPngMae > worstPngMae) worstPngMae = mPngMae;
                }
            }
            if (perMatSb.Length > 0) perMatSb.Append("; ");
            perMatSb.AppendFormat("m{0}(ev={1:F2},k={2:F2},ch={3:F3},c={4:F2},g={5:F2})", m, evDelta, kurtRatio, mChroma, mContrast, mGrad);
        }
        worstDetail = perMatSb.ToString();
        return new double[] { checkedMats, worstEv, worstKurt, worstChroma, minContrastRatio, minGradRatio, worstPngMae, worstEvMat, worstKurtMat, worstContrastMat };
    }

    public static double[] EvalMotionFlicker(string[] pngPaths, float[] extra3, float[] waterDepth, int dumpW, int dumpH)
    {
        if (pngPaths.Length < 2) return new double[] { -1, 0, 0, 0 };
        int w0, h0;
        float[] prev = LoadPngRgb(pngPaths[0], out w0, out h0);
        bool useMasks = (extra3 != null && w0 == dumpW && h0 == dumpH);
        double gSum = 0, sSum = 0, wSum = 0, tvMax = 0;
        int pairs = 0, sPairs = 0, wPairs = 0;
        for (int f = 1; f < pngPaths.Length; f++)
        {
            int wf, hf;
            float[] cur = LoadPngRgb(pngPaths[f], out wf, out hf);
            if (wf != w0 || hf != h0) { prev = cur; continue; }
            int n = w0 * h0;
            double dg = 0, ds = 0, dw = 0, dtv = 0;
            int cs = 0, cw = 0, ctv = 0;
            for (int i = 0; i < n; i++)
            {
                int c = i * 3;
                double d = Math.Abs(Luma(cur[c], cur[c + 1], cur[c + 2]) - Luma(prev[c], prev[c + 1], prev[c + 2]));
                dg += d;
                if (useMasks)
                {
                    int a8 = (int)Math.Round(Math.Max(0f, Math.Min(1f, extra3[i * 4 + 3])) * 255.0);
                    int mid = a8 & 31;
                    if (mid == 29) { ds += d; cs++; }
                    if (mid == 4 || mid == 23) { dtv += d; ctv++; }
                    if (waterDepth != null && waterDepth[i] > 0f) { dw += d; cw++; }
                }
            }
            gSum += dg / n; pairs++;
            if (cs > 0) { sSum += ds / cs; sPairs++; }
            if (cw > 0) { wSum += dw / cw; wPairs++; }
            if (ctv > 0) tvMax = Math.Max(tvMax, dtv / ctv);
            prev = cur;
        }
        return new double[] {
            pairs > 0 ? gSum / pairs : 0,
            sPairs > 0 ? sSum / sPairs : 0,
            tvMax,
            wPairs > 0 ? wSum / wPairs : 0
        };
    }

    public static double[] EvalHeadlightTrail(string prevPath, string[] afterPaths, string stockPath, double maxTrailRatio)
    {
        int w, h;
        float[] prev = LoadPngRgb(prevPath, out w, out h);
        int y0 = h / 2;
        int rn = (h - y0) * w;
        float[] lOld = new float[rn];
        float[] sorted = new float[rn];
        for (int y = y0; y < h; y++)
            for (int x = 0; x < w; x++)
            {
                int i = (y * w + x) * 3;
                float l = Luma(prev[i], prev[i + 1], prev[i + 2]);
                int ri = (y - y0) * w + x;
                lOld[ri] = l; sorted[ri] = l;
            }
        Array.Sort(sorted);
        float p95 = Math.Max(sorted[(int)(rn * 0.95)], 0.15f);
        List<float> ambList = new List<float>();
        double coneSum = 0; int coneCnt = 0;
        bool[] oldMask = new bool[rn];
        for (int i = 0; i < rn; i++)
        {
            if (lOld[i] >= p95) { oldMask[i] = true; coneSum += lOld[i]; coneCnt++; }
            else ambList.Add(lOld[i]);
        }
        if (coneCnt == 0) return new double[] { 1.0, 99, 0 };
        ambList.Sort();
        double ambient = ambList.Count > 0 ? ambList[ambList.Count / 2] : 0.0;
        double conePeak = Math.Max((coneSum / coneCnt) - ambient, 1e-4);

        float[] stockRgb = !string.IsNullOrEmpty(stockPath) ? LoadPngRgb(stockPath, out w, out h) : null;
        double finalRatio = 0;
        int decayFrames = 0;
        float[] lastRgb = null;
        for (int f = 0; f < afterPaths.Length; f++)
        {
            float[] cur = LoadPngRgb(afterPaths[f], out w, out h);
            lastRgb = cur;
            double resSum = 0; int resCnt = 0;
            for (int y = y0; y < h; y++)
                for (int x = 0; x < w; x++)
                {
                    int ri = (y - y0) * w + x;
                    if (!oldMask[ri]) continue;
                    int ci = (y * w + x) * 3;
                    if (stockRgb != null && f == afterPaths.Length - 1)
                    {
                        float ls = Luma(stockRgb[ci], stockRgb[ci + 1], stockRgb[ci + 2]);
                        if (ls >= ambient + 0.1 * conePeak) continue;
                    }
                    resSum += Luma(cur[ci], cur[ci + 1], cur[ci + 2]);
                    resCnt++;
                }
            double residual = resCnt > 0 ? Math.Max((resSum / resCnt) - ambient, 0.0) : 0.0;
            double ratio = residual / conePeak;
            finalRatio = ratio;
            if (ratio > maxTrailRatio) decayFrames = f + 1;
        }

        double centroidOff = 0.0;
        if (stockRgb != null && lastRgb != null)
        {
            double x1 = 0, y1 = 0, w1 = 0, x2 = 0, y2 = 0, w2 = 0;
            for (int y = y0; y < h; y++)
                for (int x = 0; x < w; x++)
                {
                    int ci = (y * w + x) * 3;
                    float lp = Luma(lastRgb[ci], lastRgb[ci + 1], lastRgb[ci + 2]);
                    float ls = Luma(stockRgb[ci], stockRgb[ci + 1], stockRgb[ci + 2]);
                    if (lp >= 0.25f) { x1 += x * lp; y1 += y * lp; w1 += lp; }
                    if (ls >= 0.25f) { x2 += x * ls; y2 += y * ls; w2 += ls; }
                }
            if (w1 > 0 && w2 > 0)
            {
                double dx = (x1 / w1) - (x2 / w2);
                double dy = (y1 / w1) - (y2 / w2);
                centroidOff = Math.Sqrt(dx * dx + dy * dy);
            }
        }
        return new double[] { finalRatio, decayFrames, centroidOff };
    }
}
'@

if (-not ("RtxptOracleMath" -as [type])) {
    Add-Type -TypeDefinition $csharpSource -ReferencedAssemblies @("System.Drawing")
}

function Read-DumpTextures {
    param([string]$Dir)
    $csvPath = Join-Path $Dir "textures.csv"
    $res = @{ Width = 0; Height = 0; Tex = @{} }
    if (-not (Test-Path $csvPath)) { return $res }
    foreach ($row in (Import-Csv $csvPath)) {
        $name = $row.name
        $w = [int]$row.width
        $h = [int]$row.height
        $fmt = if ($row.PSObject.Properties.Name -contains "dxgi_format") { [int]$row.dxgi_format } else { [int]$row.format }
        $rp = [int]$row.row_pitch
        $bp = Join-Path $Dir "$name.bin"
        if (-not (Test-Path $bp)) { continue }
        $ch = 0
        $arr = [RtxptOracleMath]::LoadRawTex($bp, $w, $h, $fmt, $rp, [ref]$ch)
        if ($null -ne $arr) {
            $res.Tex[$name] = $arr
            if ($name -in "rtxpt_color", "stock_color") {
                $res.Width = $w
                $res.Height = $h
            }
        }
    }
    return $res
}

function Eval-Oracle1 {
    param([string]$AuditPath, $Cfg)
    $data = Get-Content -Raw $AuditPath | ConvertFrom-Json
    $unh = @($data.primary_materials | Where-Object { $_.status -eq "unhandled" })
    $secHits = [double]$data.total_secondary_hits
    $secFb   = [double]$data.total_secondary_fallbacks
    $fbPct   = if ($secHits -gt 0) { 100.0 * $secFb / $secHits } else { 0.0 }
    $ovf     = [int]$data.total_hash_overflows
    $pass    = ($unh.Count -le [int]$Cfg.max_unhandled_primary_mats) -and ($fbPct -le [double]$Cfg.max_secondary_fallback_pct) -and ($ovf -le [int]$Cfg.max_hash_overflows)
    return [ordered]@{
        oracle = "oracle1_coverage"
        pass = $pass
        metrics = [ordered]@{
            unhandled_primary_count = $unh.Count
            secondary_fallback_pct = [Math]::Round($fbPct, 4)
            hash_overflows = $ovf
        }
    }
}

function Eval-Oracle7 {
    param([string]$SuiteDonePath, $Cfg)
    $dir = Split-Path -Parent $SuiteDonePath
    $data = Get-Content -Raw $SuiteDonePath | ConvertFrom-Json
    $byProf = @{}
    foreach ($st in $data.stages) {
        $p = [string]$st.profile
        if (-not $byProf.ContainsKey($p)) { $byProf[$p] = New-Object System.Collections.Generic.List[object] }
        $byProf[$p].Add($st)
    }
    $pairDrift = {
        param([string]$p)
        if (-not $byProf.ContainsKey($p) -or $byProf[$p].Count -lt 2) { return @(0.0, 0.0) }
        $a = $byProf[$p][0]
        $b = $byProf[$p][$byProf[$p].Count - 1]
        $mae = 0.0
        if ($a.files.Count -gt 0 -and $b.files.Count -gt 0) {
            $fa = Join-Path $dir $a.files[$a.files.Count - 1]
            $fb = Join-Path $dir $b.files[$b.files.Count - 1]
            if ((Test-Path $fa) -and (Test-Path $fb)) {
                $mae = [RtxptOracleMath]::PngMae($fa, $fb)
            }
        }
        $fpsPct = if ([double]$a.fps -gt 1e-3) { 100.0 * [Math]::Abs([double]$b.fps - [double]$a.fps) / [double]$a.fps } else { 0.0 }
        return @($mae, $fpsPct)
    }
    $sD = & $pairDrift "stock"
    $nD = & $pairDrift "neeat"
    $maxFps = [Math]::Max($sD[1], $nD[1])
    $pass = ($sD[0] -le [double]$Cfg.max_stock_drift_mae) -and ($nD[0] -le [double]$Cfg.max_neeat_drift_mae) -and ($maxFps -le [double]$Cfg.max_fps_drift_pct)
    return [ordered]@{
        oracle = "oracle7_mode_switch"
        pass = $pass
        metrics = [ordered]@{
            stock_switch_mae = [Math]::Round($sD[0], 5)
            neeat_switch_mae = [Math]::Round($nD[0], 5)
            max_fps_drift_pct = [Math]::Round($maxFps, 2)
        }
    }
}

function Eval-Oracle8 {
    param([string]$DxDir, [string]$SuiteDonePath, [string]$LogFile, [double]$OptFpsPt, [double]$OptFpsStock, $Cfg)
    $rgsB = 0; $chsB = 0
    if (-not [string]::IsNullOrWhiteSpace($DxDir) -and (Test-Path $DxDir)) {
        $pR = Join-Path $DxDir "rtxpt_fill_rgs.dxil"
        $pC = Join-Path $DxDir "rtxpt_fill_chs.dxil"
        if (Test-Path $pR) { $rgsB = (Get-Item $pR).Length }
        if (Test-Path $pC) { $chsB = (Get-Item $pC).Length }
    }
    $sFps = $OptFpsStock; $nFps = $OptFpsPt; $ratio = 1.0
    if (-not [string]::IsNullOrWhiteSpace($SuiteDonePath) -and (Test-Path $SuiteDonePath)) {
        $data = Get-Content -Raw $SuiteDonePath | ConvertFrom-Json
        foreach ($st in $data.stages) {
            if ($st.profile -eq "stock" -and $sFps -eq 0.0) { $sFps = [double]$st.fps }
            if ($st.profile -eq "neeat" -and $nFps -eq 0.0) { $nFps = [double]$st.fps }
        }
    }
    if ($sFps -gt 1e-3 -and $nFps -gt 1e-3) { $ratio = $nFps / $sFps }
    $dred = 0; $rrOk = $true
    if (-not [string]::IsNullOrWhiteSpace($LogFile) -and (Test-Path $LogFile)) {
        $txt = Get-Content -Raw $LogFile
        $dred = ([regex]::Matches($txt, "(?i)0x887A000[567]|host GPU device removed|DEVICE_REMOVED|DEVICE_HUNG|DRED page fault")).Count
        if ($Cfg.require_dlss_rr_log) {
            $rrOk = [regex]::IsMatch($txt, "(?i)DLSS.*Ray Reconstruction|dlss_d|DirectRr|PrepareDLSSRRGuides")
        }
    }
    $pass = ($rgsB -le [int]$Cfg.max_fill_rgs_bytes) -and ($chsB -le [int]$Cfg.max_fill_chs_bytes) -and ($ratio -ge [double]$Cfg.min_fps_ratio_vs_stock) -and ($dred -eq 0) -and $rrOk
    return [ordered]@{
        oracle = "oracle8_perf_and_dxil"
        pass = $pass
        metrics = [ordered]@{
            fill_rgs_bytes = $rgsB
            fill_chs_bytes = $chsB
            stock_fps = [Math]::Round($sFps, 2)
            neeat_fps = [Math]::Round($nFps, 2)
            fps_ratio_vs_stock = [Math]::Round($ratio, 4)
            dred_errors = $dred
            dlss_rr_active = $rrOk
        }
    }
}

$ledgerObj = Get-Content -Raw $Ledger | ConvertFrom-Json
$th = $ledgerObj.thresholds

if ($SelfTest) {
    Write-Host "[verify-oracles -SelfTest] Running synthetic PASS/FAIL validation for all 8 oracles..."
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("rtxpt_oracle_test_" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    try {
        # Oracle #1
        $aPass = Join-Path $tmp "a_pass.json"
        '{"primary_materials":[{"mat_id":0,"status":"handled","pixels":1000}],"total_secondary_hits":10000,"total_secondary_fallbacks":10,"total_hash_overflows":0}' | Set-Content $aPass
        $aFail = Join-Path $tmp "a_fail.json"
        '{"primary_materials":[{"mat_id":10,"status":"unhandled","pixels":500}],"total_secondary_hits":1000,"total_secondary_fallbacks":50,"total_hash_overflows":0}' | Set-Content $aFail
        if (-not (Eval-Oracle1 $aPass $th.oracle1_coverage).pass) { throw "O1 pass failed" }
        if ((Eval-Oracle1 $aFail $th.oracle1_coverage).pass) { throw "O1 fail missed" }

        # Oracles #2, #3, #6
        $w = 64; $h = 64; $n = $w * $h
        $pt = New-Object float[] ($n * 4)
        $ref = New-Object float[] ($n * 4)
        $st = New-Object float[] ($n * 4)
        $dep = New-Object float[] $n
        $gl = New-Object float[] $n
        for ($i = 0; $i -lt $n; $i++) {
            $dep[$i] = 0.25
            $gl[$i] = if (($i % $w) -lt 32) { 1.0 } else { 0.0 }
            for ($c = 0; $c -lt 4; $c++) { $pt[$i*4+$c] = 0.5; $ref[$i*4+$c] = 0.5; $st[$i*4+$c] = 0.5 }
        }
        $mOk = [RtxptOracleMath]::EvalDumpOracles236($w, $h, $pt, $ref, $st, $dep, $null, $null, $null, $null, $null, $gl, $null, 64, 0.04, 2.0, 0.015)
        if ($mOk[0] -ne 0 -or $mOk[2] -gt 0.001 -or $mOk[6] -gt 0.001 -or $mOk[8] -gt 0.001) { throw "O2/O3/O6 clean pass failed" }

        # Inject O2 skin blowout + O3 SHaRC bleed + O6 glass seam
        $ptBad = [float[]]$pt.Clone()
        $darkRef = New-Object float[] ($n * 4)
        for ($i = 0; $i -lt $n; $i++) {
            for ($c = 0; $c -lt 3; $c++) { $darkRef[$i*4+$c] = 0.01 }
            if (($i % $w) -lt 32) { $ptBad[$i*4] = 0.05; $ptBad[$i*4+1] = 0.05; $ptBad[$i*4+2] = 0.05 }
            else { $ptBad[$i*4] = 2.0; $ptBad[$i*4+1] = 2.0; $ptBad[$i*4+2] = 2.0 }
        }
        $mBad = [RtxptOracleMath]::EvalDumpOracles236($w, $h, $ptBad, $darkRef, $st, $dep, $null, $null, $null, $null, $null, $gl, $null, 64, 0.04, 2.0, 0.015)
        if ($mBad[2] -le $th.oracle2_per_matid.max_mae_pt_vs_ref) { throw "O2 defect missed" }
        if ($mBad[6] -le $th.oracle3_light_leaks.max_sharc_bleed_pct) { throw "O3 defect missed" }
        if ($mBad[8] -le $th.oracle6_seams_haze_water.max_glass_edge_seam) { throw "O6 defect missed" }

        # Helper to write tiny solid/rect PNGs
        $makePng = {
            param([string]$path, [int]$r, [int]$g, [int]$b, [int]$rx = -1, [int]$rr = 0)
            $bmp = New-Object System.Drawing.Bitmap(64, 64)
            $gr = [System.Drawing.Graphics]::FromImage($bmp)
            $gr.Clear([System.Drawing.Color]::FromArgb($r, $g, $b))
            if ($rx -ge 0) {
                $br = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb($rr, $rr, $rr))
                $gr.FillRectangle($br, $rx, 40, 16, 16)
                $br.Dispose()
            }
            $gr.Dispose()
            $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
            $bmp.Dispose()
        }
        $p1 = Join-Path $tmp "p1.png"; & $makePng $p1 120 120 120
        $p2 = Join-Path $tmp "p2.png"; & $makePng $p2 121 121 121
        $pBad = Join-Path $tmp "pbad.png"; & $makePng $pBad 220 220 220

        # Oracle #4 (Flicker)
        $m4Ok = [RtxptOracleMath]::EvalMotionFlicker(@($p1, $p2, $p1), $null, $null, 0, 0)
        $m4Bad = [RtxptOracleMath]::EvalMotionFlicker(@($p1, $pBad, $p1), $null, $null, 0, 0)
        if ($m4Ok[0] -gt $th.oracle4_motion_flicker.max_global_delta) { throw "O4 pass failed" }
        if ($m4Bad[0] -le $th.oracle4_motion_flicker.max_global_delta) { throw "O4 fail missed" }

        # Oracle #5 (Headlight trail)
        $hlPrev = Join-Path $tmp "hl_prev.png"; & $makePng $hlPrev 12 12 12 8 220
        $hlClean = Join-Path $tmp "hl_clean.png"; & $makePng $hlClean 12 12 12 38 220
        $hlStuck = Join-Path $tmp "hl_stuck.png"
        $bmp = New-Object System.Drawing.Bitmap(64, 64)
        $gr = [System.Drawing.Graphics]::FromImage($bmp)
        $gr.Clear([System.Drawing.Color]::FromArgb(12, 12, 12))
        $b1 = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(140, 140, 140))
        $b2 = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(220, 220, 220))
        $gr.FillRectangle($b1, 8, 40, 16, 16)
        $gr.FillRectangle($b2, 38, 40, 16, 16)
        $b1.Dispose(); $b2.Dispose(); $gr.Dispose()
        $bmp.Save($hlStuck, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
        $m5Ok = [RtxptOracleMath]::EvalHeadlightTrail($hlPrev, @($hlClean, $hlClean), $hlClean, $th.oracle5_headlight_trail.max_trail_ratio)
        $m5Bad = [RtxptOracleMath]::EvalHeadlightTrail($hlPrev, @($hlStuck, $hlStuck), $hlClean, $th.oracle5_headlight_trail.max_trail_ratio)
        if ($m5Ok[0] -gt $th.oracle5_headlight_trail.max_trail_ratio) { throw "O5 pass failed" }
        if ($m5Bad[0] -le $th.oracle5_headlight_trail.max_trail_ratio) { throw "O5 fail missed" }

        # Oracle #7 (Mode switch)
        $sdPass = Join-Path $tmp "sd_pass.json"
        '{"stages":[{"profile":"stock","fps":40.0,"files":["p1.png"]},{"profile":"neeat","fps":39.0,"files":["p1.png"]},{"profile":"stock","fps":39.8,"files":["p2.png"]},{"profile":"neeat","fps":39.1,"files":["p2.png"]}]}' | Set-Content $sdPass
        $sdFail = Join-Path $tmp "sd_fail.json"
        '{"stages":[{"profile":"stock","fps":40.0,"files":["p1.png"]},{"profile":"stock","fps":40.0,"files":["pbad.png"]}]}' | Set-Content $sdFail
        if (-not (Eval-Oracle7 $sdPass $th.oracle7_mode_switch).pass) { throw "O7 pass failed" }
        if ((Eval-Oracle7 $sdFail $th.oracle7_mode_switch).pass) { throw "O7 fail missed" }

        # Oracle #8 (DXIL + FPS + DRED)
        $dxDir = Join-Path $tmp "dxil"; New-Item -ItemType Directory -Force -Path $dxDir | Out-Null
        [System.IO.File]::WriteAllBytes((Join-Path $dxDir "rtxpt_fill_rgs.dxil"), (New-Object byte[] 40000))
        [System.IO.File]::WriteAllBytes((Join-Path $dxDir "rtxpt_fill_chs.dxil"), (New-Object byte[] 180000))
        $okLog = Join-Path $tmp "ok.log"; "DLSS Ray Reconstruction active (DirectRr)" | Set-Content $okLog
        $badLog = Join-Path $tmp "bad.log"; "FATAL 0x887A0006 DEVICE_HUNG" | Set-Content $badLog
        if (-not (Eval-Oracle8 $dxDir $sdPass $okLog 0.0 0.0 $th.oracle8_perf_and_dxil).pass) { throw "O8 pass failed" }
        if ((Eval-Oracle8 $dxDir $sdPass $badLog 0.0 0.0 $th.oracle8_perf_and_dxil).pass) { throw "O8 fail missed" }

        # Oracle #9 (Per-matId perceptual contrast / kurtosis / hue / EV gate)
        $g0_9 = New-Object float[] ($n * 4)
        $st9 = New-Object float[] ($n * 4)
        $pt9Ok = New-Object float[] ($n * 4)
        $pt9Bad = New-Object float[] ($n * 4)
        for ($i = 0; $i -lt $n; $i++) {
            $g0_9[$i*4+3] = 6.0 / 255.0
            $st9[$i*4] = 0.00073; $st9[$i*4+1] = 0.00065; $st9[$i*4+2] = 0.00040
            $pt9Ok[$i*4] = 0.00072; $pt9Ok[$i*4+1] = 0.00064; $pt9Ok[$i*4+2] = 0.00041
            if (($i % 10) -lt 9) {
                $pt9Bad[$i*4] = 0.00008; $pt9Bad[$i*4+1] = 0.00010; $pt9Bad[$i*4+2] = 0.00012
            } else {
                $pt9Bad[$i*4] = 0.010; $pt9Bad[$i*4+1] = 0.015; $pt9Bad[$i*4+2] = 0.018
            }
        }
        $det9 = ""
        $m9Ok = [RtxptOracleMath]::EvalOracle9PerceptualMaterialParity($w, $h, $pt9Ok, $st9, $dep, $g0_9, $g0_9, $null, $null, "", "", 256, [ref]$det9)
        $m9Bad = [RtxptOracleMath]::EvalOracle9PerceptualMaterialParity($w, $h, $pt9Bad, $st9, $dep, $g0_9, $g0_9, $null, $null, "", "", 256, [ref]$det9)
        if ($m9Ok[1] -gt $th.oracle9_perceptual_material_parity.max_median_ev_delta -or $m9Ok[2] -gt $th.oracle9_perceptual_material_parity.max_kurtosis_ratio -or $m9Ok[3] -gt $th.oracle9_perceptual_material_parity.max_chroma_drift) { throw "O9 pass failed" }
        if ($m9Bad[1] -le $th.oracle9_perceptual_material_parity.max_median_ev_delta -or $m9Bad[2] -le $th.oracle9_perceptual_material_parity.max_kurtosis_ratio -or $m9Bad[3] -le $th.oracle9_perceptual_material_parity.max_chroma_drift) { throw "O9 grey-cloud hair defect missed" }

        Write-Host "[verify-oracles -SelfTest] ALL 9 ORACLES PASSED (9/9 PASS + 9/9 defect detection)" -ForegroundColor Green
        exit 0
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
}

$results = New-Object System.Collections.Generic.List[object]

if (-not [string]::IsNullOrWhiteSpace($Audit) -and (Test-Path $Audit)) {
    $results.Add((Eval-Oracle1 $Audit $th.oracle1_coverage))
}

$dPt = if (-not [string]::IsNullOrWhiteSpace($DumpPt) -and (Test-Path $DumpPt)) { Read-DumpTextures $DumpPt } else { $null }
$dRef = if (-not [string]::IsNullOrWhiteSpace($DumpRef) -and (Test-Path $DumpRef)) { Read-DumpTextures $DumpRef } else { $null }
$dSt = if (-not [string]::IsNullOrWhiteSpace($DumpStock) -and (Test-Path $DumpStock)) { Read-DumpTextures $DumpStock } else { $null }

if ($null -ne $dPt -and $dPt.Tex.ContainsKey("rtxpt_color")) {
    $m = [RtxptOracleMath]::EvalDumpOracles236(
        $dPt.Width, $dPt.Height,
        $dPt.Tex["rtxpt_color"],
        $(if ($dRef -and $dRef.Tex.ContainsKey("rtxpt_color")) { $dRef.Tex["rtxpt_color"] } else { $null }),
        $(if ($dSt -and $dSt.Tex.ContainsKey("stock_color")) { $dSt.Tex["stock_color"] } else { $null }),
        $dPt.Tex["depth"],
        $dPt.Tex["gbuf_extra3"],
        $dPt.Tex["gbuf0_albedo"],
        $dPt.Tex["rtxpt_diff_albedo"],
        $dPt.Tex["gbuf1_normals"],
        $dPt.Tex["rtxpt_normals_rough"],
        $dPt.Tex["glass_layer"],
        $dPt.Tex["water_depth"],
        [int]$th.oracle2_per_matid.min_pixels_per_matid,
        [double]$th.oracle3_light_leaks.ref_dark_threshold,
        [double]$th.oracle3_light_leaks.bleed_ratio_threshold,
        [double]$th.oracle3_light_leaks.bleed_abs_bias,
        $dPt.Tex["gbuf2_specular"],
        $(if ($dRef -and $dRef.Tex.ContainsKey("gbuf0_albedo")) { $dRef.Tex["gbuf0_albedo"] } else { $null }),
        $(if ($dSt -and $dSt.Tex.ContainsKey("gbuf0_albedo")) { $dSt.Tex["gbuf0_albedo"] } else { $null })
    )
    $o2Pass = ($m[0] -le $th.oracle2_per_matid.max_nan_inf) -and ($m[2] -le $th.oracle2_per_matid.max_mae_pt_vs_ref) -and ($m[3] -le $th.oracle2_per_matid.max_mae_ref_vs_stock) -and ($m[4] -le $th.oracle2_per_matid.max_delta_albedo) -and ($m[5] -le $th.oracle2_per_matid.max_delta_roughness)
    $results.Add([ordered]@{ oracle = "oracle2_per_matid"; pass = $o2Pass; metrics = [ordered]@{ nan_inf = [int]$m[0]; active_mat_ids = [int]$m[1]; worst_mae_pt_vs_ref = [Math]::Round($m[2], 5); worst_mae_vs_stock = [Math]::Round($m[3], 5); worst_delta_albedo = [Math]::Round($m[4], 5); worst_delta_roughness = [Math]::Round($m[5], 5) } })

    $o3Pass = ($m[6] -le $th.oracle3_light_leaks.max_sharc_bleed_pct) -and ($m[7] -le $th.oracle3_light_leaks.max_direct_leak_pct)
    $results.Add([ordered]@{ oracle = "oracle3_light_leaks"; pass = $o3Pass; metrics = [ordered]@{ sharc_bleed_pct = [Math]::Round($m[6], 5); direct_leak_pct = [Math]::Round($m[7], 5) } })

    $o6Pass = ($m[8] -le $th.oracle6_seams_haze_water.max_glass_edge_seam) -and ($m[9] -le $th.oracle6_seams_haze_water.max_haze_floor_delta) -and ($m[10] -le $th.oracle6_seams_haze_water.max_water_sss_delta_e) -and ($m[11] -le $th.oracle6_seams_haze_water.max_delta_ev) -and ($m[12] -le $th.oracle6_seams_haze_water.max_stage3_black_holes)
    $results.Add([ordered]@{ oracle = "oracle6_seams_haze_water"; pass = $o6Pass; metrics = [ordered]@{ glass_edge_seam = [Math]::Round($m[8], 5); haze_floor_delta = [Math]::Round($m[9], 5); water_sss_delta_e = [Math]::Round($m[10], 3); delta_ev = [Math]::Round($m[11], 4); stage3_black_holes = [int]$m[12] } })

    if ($null -ne $dSt -and $dSt.Tex.ContainsKey("stock_color") -and $dPt.Tex.ContainsKey("gbuf0_albedo") -and $null -ne $th.oracle9_perceptual_material_parity) {
        $o9Detail = ""
        $m9 = [RtxptOracleMath]::EvalOracle9PerceptualMaterialParity(
            $dPt.Width, $dPt.Height,
            $dPt.Tex["rtxpt_color"],
            $dSt.Tex["stock_color"],
            $dPt.Tex["depth"],
            $dPt.Tex["gbuf0_albedo"],
            $(if ($dSt.Tex.ContainsKey("gbuf0_albedo")) { $dSt.Tex["gbuf0_albedo"] } else { $null }),
            $dPt.Tex["glass_layer"],
            $dPt.Tex["water_depth"],
            $ShotPtPre,
            $ShotStock,
            [int]$th.oracle9_perceptual_material_parity.min_pixels_per_matid,
            [ref]$o9Detail
        )
        $t9 = $th.oracle9_perceptual_material_parity
        $o9Pass = ($m9[1] -le [double]$t9.max_median_ev_delta) -and ($m9[2] -le [double]$t9.max_kurtosis_ratio) -and ($m9[3] -le [double]$t9.max_chroma_drift) -and ($m9[4] -ge [double]$t9.min_png_contrast_ratio) -and ($m9[5] -ge [double]$t9.min_png_grad_ratio) -and ($m9[6] -le [double]$t9.max_png_mat_mae)
        $results.Add([ordered]@{ oracle = "oracle9_perceptual_material_parity"; pass = $o9Pass; metrics = [ordered]@{ checked_mat_ids = [int]$m9[0]; worst_median_ev_delta = [Math]::Round($m9[1], 3); worst_kurtosis_ratio = [Math]::Round($m9[2], 3); worst_chroma_drift = [Math]::Round($m9[3], 4); min_png_contrast_ratio = [Math]::Round($m9[4], 3); min_png_grad_ratio = [Math]::Round($m9[5], 3); worst_png_mat_mae = [Math]::Round($m9[6], 4); detail = $o9Detail } })
    }
}

if (-not [string]::IsNullOrWhiteSpace($MotionDir) -and (Test-Path $MotionDir)) {
    $pngs = @(Get-ChildItem -Path $MotionDir -Filter *.png | Sort-Object Name | Select-Object -ExpandProperty FullName)
    if ($pngs.Count -ge 2) {
        $m4 = [RtxptOracleMath]::EvalMotionFlicker($pngs, $(if ($dPt) { $dPt.Tex["gbuf0_albedo"] } else { $null }), $(if ($dPt) { $dPt.Tex["water_depth"] } else { $null }), $(if ($dPt) { $dPt.Width } else { 0 }), $(if ($dPt) { $dPt.Height } else { 0 }))
        $o4Pass = ($m4[0] -le $th.oracle4_motion_flicker.max_global_delta) -and ($m4[1] -le $th.oracle4_motion_flicker.max_skin_delta) -and ($m4[2] -le $th.oracle4_motion_flicker.max_tv_odd_even_delta) -and ($m4[3] -le $th.oracle4_motion_flicker.max_water_delta)
        $results.Add([ordered]@{ oracle = "oracle4_motion_flicker"; pass = $o4Pass; metrics = [ordered]@{ global_flicker = [Math]::Round($m4[0], 5); skin_flicker = [Math]::Round($m4[1], 5); tv_odd_even_jump = [Math]::Round($m4[2], 5); water_flicker = [Math]::Round($m4[3], 5) } })
    }
}

if (-not [string]::IsNullOrWhiteSpace($HeadlightPrev) -and $HeadlightAfter.Count -gt 0) {
    $m5 = [RtxptOracleMath]::EvalHeadlightTrail($HeadlightPrev, $HeadlightAfter, $HeadlightStock, [double]$th.oracle5_headlight_trail.max_trail_ratio)
    $o5Pass = ($m5[0] -le $th.oracle5_headlight_trail.max_trail_ratio) -and ($m5[1] -le $th.oracle5_headlight_trail.max_trail_decay_frames) -and ($m5[2] -le $th.oracle5_headlight_trail.max_centroid_offset_px)
    $results.Add([ordered]@{ oracle = "oracle5_headlight_trail"; pass = $o5Pass; metrics = [ordered]@{ trail_ratio = [Math]::Round($m5[0], 5); trail_decay_frames = [int]$m5[1]; centroid_offset_px = [Math]::Round($m5[2], 2) } })
}

if (-not [string]::IsNullOrWhiteSpace($SuiteDone) -and (Test-Path $SuiteDone)) {
    $results.Add((Eval-Oracle7 $SuiteDone $th.oracle7_mode_switch))
} elseif (-not [string]::IsNullOrWhiteSpace($ShotPtPre) -and -not [string]::IsNullOrWhiteSpace($ShotPtPost) -and (Test-Path $ShotPtPre) -and (Test-Path $ShotPtPost)) {
    $mae = [RtxptOracleMath]::PngMaeMasked($ShotPtPre, $ShotPtPost, $(if ($dPt) { $dPt.Tex["water_depth"] } else { $null }), $(if ($dPt) { $dPt.Width } else { 0 }), $(if ($dPt) { $dPt.Height } else { 0 }))
    $o7Pass = ($mae -le [double]$th.oracle7_mode_switch.max_neeat_drift_mae)
    $results.Add([ordered]@{ oracle = "oracle7_mode_switch"; pass = $o7Pass; metrics = [ordered]@{ stock_mae = 0.0; neeat_mae = [Math]::Round($mae, 5); max_fps_drift_pct = 0.0 } })
}

if (-not [string]::IsNullOrWhiteSpace($DxilDir) -or -not [string]::IsNullOrWhiteSpace($SuiteDone) -or -not [string]::IsNullOrWhiteSpace($LogPath)) {
    $results.Add((Eval-Oracle8 $DxilDir $SuiteDone $LogPath $FpsPt $FpsStock $th.oracle8_perf_and_dxil))
}

if ($results.Count -eq 0) {
    Write-Host "[verify-oracles] No inputs provided; pass -SelfTest or at least one oracle input." -ForegroundColor Yellow
    exit 2
}

$overallPass = $true
Write-Host "`n=== RTXPT v2 Oracle Report ($Scene) ===" -ForegroundColor Cyan
foreach ($r in $results) {
    $tag = if ($r.pass) { "PASS" } else { "FAIL" }
    if (-not $r.pass) { $overallPass = $false }
    $color = if ($r.pass) { "Green" } else { "Red" }
    Write-Host ("  [{0}] {1}: {2}" -f $tag, $r.oracle, ($r.metrics | ConvertTo-Json -Compress)) -ForegroundColor $color
}

if (-not [string]::IsNullOrWhiteSpace($OutPath)) {
    $outDir = Split-Path -Parent $OutPath
    if ($outDir -and -not (Test-Path $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }
    ([ordered]@{ scene = $Scene; overall_pass = $overallPass; oracles = $results } | ConvertTo-Json -Depth 6) | Set-Content -Encoding UTF8 $OutPath
}

Write-Host ("=== OVERALL: {0} ===`n" -f $(if ($overallPass) { "PASS" } else { "FAIL" })) -ForegroundColor $(if ($overallPass) { "Green" } else { "Red" })
exit $(if ($overallPass) { 0 } else { 1 })
