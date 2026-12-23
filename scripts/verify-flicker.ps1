param(
    [Parameter(Mandatory=$true)][string]$ShotDir,
    [string]$Pattern = "rr-f*.png",
    [double]$MaxMeanDelta = 2.0,
    [double]$MaxP95Delta = 10.0
)

$ErrorActionPreference = "Stop"

$code = @'
using System;
using System.IO;
using System.Linq;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public static class RtxptV2FlickerCheck {
    static byte[] ReadRgbDownsampled(string path, out int w, out int h) {
        using (Bitmap bmp = new Bitmap(path)) {
            int sw = bmp.Width, sh = bmp.Height;
            // Sample every 4th pixel (960x540 for 4K) for <100ms exact per-frame temporal metrics.
            int step = Math.Max(1, sw / 960);
            w = sw / step;
            h = sh / step;
            byte[] dst = new byte[w * h * 3];
            Rectangle rect = new Rectangle(0, 0, sw, sh);
            BitmapData bd = bmp.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format24bppRgb);
            try {
                int stride = bd.Stride;
                byte[] row = new byte[stride];
                int di = 0;
                for (int y = 0; y < h; y++) {
                    IntPtr ptr = IntPtr.Add(bd.Scan0, y * step * stride);
                    Marshal.Copy(ptr, row, 0, stride);
                    for (int x = 0; x < w; x++) {
                        int si = x * step * 3;
                        dst[di++] = row[si + 2]; // R
                        dst[di++] = row[si + 1]; // G
                        dst[di++] = row[si + 0]; // B
                    }
                }
            } finally {
                bmp.UnlockBits(bd);
            }
            return dst;
        }
    }

    public static int Run(string dir, string pattern, double maxMean, double maxP95) {
        string[] files = Directory.GetFiles(dir, pattern).OrderBy(f => f, StringComparer.OrdinalIgnoreCase).ToArray();
        if (files.Length < 2) {
            Console.WriteLine("Need >= 2 frames in " + dir + " matching " + pattern + " (found " + files.Length + ")");
            return 2;
        }
        int n = files.Length;
        byte[][] imgs = new byte[n][];
        double[] meanLuma = new double[n];
        int w = 0, h = 0;
        for (int i = 0; i < n; i++) {
            imgs[i] = ReadRgbDownsampled(files[i], out w, out h);
            double sum = 0;
            byte[] buf = imgs[i];
            int px = w * h;
            for (int p = 0; p < px; p++) {
                int o = p * 3;
                sum += 0.2126 * buf[o] + 0.7152 * buf[o + 1] + 0.0722 * buf[o + 2];
            }
            meanLuma[i] = sum / px;
        }

        Console.WriteLine("=== Temporal Flicker Check: " + dir + " (" + n + " frames, " + w + "x" + h + " grid) ===");
        for (int i = 0; i < n; i++) {
            Console.WriteLine(string.Format("  {0,-16} meanLuma={1,6:F2}", Path.GetFileName(files[i]), meanLuma[i]));
        }

        double worstMean = 0, worstP95 = 0, worstLumaJump = 0;
        int pxCount = w * h;
        int[] hist = new int[256];
        Console.WriteLine("--- Consecutive Frame-to-Frame Deltas (sRGB 0..255) ---");
        for (int i = 1; i < n; i++) {
            Array.Clear(hist, 0, 256);
            byte[] a = imgs[i - 1], b = imgs[i];
            double sumAbs = 0;
            int bigJump = 0;
            for (int p = 0; p < pxCount; p++) {
                int o = p * 3;
                double la = 0.2126 * a[o] + 0.7152 * a[o + 1] + 0.0722 * a[o + 2];
                double lb = 0.2126 * b[o] + 0.7152 * b[o + 1] + 0.0722 * b[o + 2];
                double d = Math.Abs(lb - la);
                sumAbs += d;
                int bin = Math.Min(255, (int)Math.Round(d));
                hist[bin]++;
                if (d >= 15.0) bigJump++;
            }
            double meanD = sumAbs / pxCount;
            int p95Target = (int)(pxCount * 0.95);
            int p99Target = (int)(pxCount * 0.99);
            int acc = 0, p95 = 0, p99 = 0;
            for (int k = 0; k < 256; k++) {
                acc += hist[k];
                if (p95 == 0 && acc >= p95Target) p95 = k;
                if (p99 == 0 && acc >= p99Target) { p99 = k; break; }
            }
            double lumaJump = Math.Abs(meanLuma[i] - meanLuma[i - 1]);
            worstMean = Math.Max(worstMean, meanD);
            worstP95 = Math.Max(worstP95, p95);
            worstLumaJump = Math.Max(worstLumaJump, lumaJump);
            Console.WriteLine(string.Format(
                "  {0} -> {1} | meanAbsD={2,5:F2} | p95={3,3} | p99={4,3} | px>=15={5,5:F2}% | globalLumaJump={6,5:F2}",
                Path.GetFileName(files[i - 1]), Path.GetFileName(files[i]),
                meanD, p95, p99, 100.0 * bigJump / pxCount, lumaJump));
        }

        bool pass = (worstMean <= maxMean) && (worstP95 <= maxP95);
        Console.WriteLine(string.Format(
            "SUMMARY: worstMeanAbsD={0:F2} (limit {1:F2}) | worstP95={2:F0} (limit {3:F0}) | worstGlobalLumaJump={4:F2} | {5}",
            worstMean, maxMean, worstP95, maxP95, worstLumaJump, pass ? "PASS" : "FAIL_FLICKER"));
        return pass ? 0 : 1;
    }
}
'@

Add-Type -TypeDefinition $code -ReferencedAssemblies System.Drawing
$rc = [RtxptV2FlickerCheck]::Run((Resolve-Path $ShotDir).Path, $Pattern, $MaxMeanDelta, $MaxP95Delta)
exit $rc
