param(
    [Parameter(Mandatory=$true)][string]$DumpDir
)

$ErrorActionPreference = "Stop"

$code = @'
using System;
using System.IO;
using System.Drawing;
using System.Drawing.Imaging;

public static class RtxptV2DumpInspect {
    static float HalfToFloat(ushort h) {
        int s = (h >> 15) & 1;
        int e = (h >> 10) & 31;
        int m = h & 1023;
        if (e == 0) return (s != 0 ? -1f : 1f) * (float)(m * Math.Pow(2.0, -24.0));
        if (e == 31) return m == 0 ? (s != 0 ? float.NegativeInfinity : float.PositiveInfinity) : float.NaN;
        return (s != 0 ? -1f : 1f) * (float)((1.0 + m / 1024.0) * Math.Pow(2.0, e - 15));
    }

    public static void Run(string dir) {
        string metaPath = Path.Combine(dir, "meta.json");
        if (File.Exists(metaPath)) {
            Console.WriteLine("=== meta.json ===");
            Console.WriteLine(File.ReadAllText(metaPath));
        }
        string[] lines = File.ReadAllLines(Path.Combine(dir, "textures.csv"));
        Console.WriteLine("=== Textures ===");
        for (int i = 1; i < lines.Length; i++) {
            if (string.IsNullOrWhiteSpace(lines[i])) continue;
            string[] p = lines[i].Split(',');
            string name = p[0].Trim();
            int w = int.Parse(p[1]);
            int h = int.Parse(p[2]);
            int fmt = int.Parse(p[3]);
            int pitch = int.Parse(p[4]);
            int bpp = pitch / w;
            byte[] data = File.ReadAllBytes(Path.Combine(dir, name + ".bin"));

            long nonZero = 0, nans = 0, total = (long)w * h;
            double sumR = 0, sumG = 0, sumB = 0;
            float maxV = 0;
            float cr = 0, cg = 0, cb = 0, ca = 0;

            int pw = w / 2, ph = h / 2;
            using (Bitmap bmp = new Bitmap(pw, ph, PixelFormat.Format24bppRgb)) {
                for (int y = 0; y < h; y++) {
                    int rowOff = y * pitch;
                    for (int x = 0; x < w; x++) {
                        int o = rowOff + x * bpp;
                        float r = 0, g = 0, b = 0, a = 1;
                        if (fmt == 10 && bpp >= 8) {
                            r = HalfToFloat(BitConverter.ToUInt16(data, o));
                            g = HalfToFloat(BitConverter.ToUInt16(data, o + 2));
                            b = HalfToFloat(BitConverter.ToUInt16(data, o + 4));
                            a = HalfToFloat(BitConverter.ToUInt16(data, o + 6));
                        } else if ((fmt == 28 || fmt == 29) && bpp >= 4) {
                            r = data[o] / 255f; g = data[o + 1] / 255f; b = data[o + 2] / 255f; a = data[o + 3] / 255f;
                        } else if (fmt == 24 && bpp >= 4) {
                            uint v = BitConverter.ToUInt32(data, o);
                            r = (v & 1023) / 1023f; g = ((v >> 10) & 1023) / 1023f; b = ((v >> 20) & 1023) / 1023f; a = ((v >> 30) & 3) / 3f;
                        } else if (fmt == 34 && bpp >= 4) {
                            r = HalfToFloat(BitConverter.ToUInt16(data, o));
                            g = HalfToFloat(BitConverter.ToUInt16(data, o + 2));
                            b = 0f; a = 1f;
                        }
                        if (float.IsNaN(r) || float.IsNaN(g) || float.IsNaN(b) || float.IsInfinity(r) || float.IsInfinity(g) || float.IsInfinity(b)) {
                            nans++;
                            continue;
                        }
                        if (Math.Abs(r) > 1e-6f || Math.Abs(g) > 1e-6f || Math.Abs(b) > 1e-6f) nonZero++;
                        sumR += r; sumG += g; sumB += b;
                        float m = Math.Max(Math.Abs(r), Math.Max(Math.Abs(g), Math.Abs(b)));
                        if (m > maxV) maxV = m;
                        if (x == w / 2 && y == h / 2) { cr = r; cg = g; cb = b; ca = a; }

                        if ((x & 1) == 0 && (y & 1) == 0 && (x / 2) < pw && (y / 2) < ph) {
                            float tr = r, tg = g, tb = b;
                            if (name.Contains("color")) {
                                tr = Math.Max(0f, tr); tg = Math.Max(0f, tg); tb = Math.Max(0f, tb);
                                tr = tr / (1f + tr); tg = tg / (1f + tg); tb = tb / (1f + tb);
                                tr = (float)Math.Pow(tr, 1.0 / 2.2);
                                tg = (float)Math.Pow(tg, 1.0 / 2.2);
                                tb = (float)Math.Pow(tb, 1.0 / 2.2);
                            } else if (name.Contains("normals")) {
                                tr = tr * 0.5f + 0.5f; tg = tg * 0.5f + 0.5f; tb = tb * 0.5f + 0.5f;
                            } else if (name.Contains("motion")) {
                                tr = Math.Abs(r) * 10f; tg = Math.Abs(g) * 10f; tb = 0f;
                            }
                            int ir = Math.Max(0, Math.Min(255, (int)(tr * 255f)));
                            int ig = Math.Max(0, Math.Min(255, (int)(tg * 255f)));
                            int ib = Math.Max(0, Math.Min(255, (int)(tb * 255f)));
                            bmp.SetPixel(x / 2, y / 2, Color.FromArgb(ir, ig, ib));
                        }
                    }
                }
                bmp.Save(Path.Combine(dir, name + ".png"), ImageFormat.Png);
            }
            Console.WriteLine(string.Format(
                "{0,-22} fmt={1,2} bpp={2} nonZero={3,5:F1}% nans={4,5} max={5,9:F3} mean=({6:F3},{7:F3},{8:F3}) center=({9:F3},{10:F3},{11:F3},{12:F3})",
                name, fmt, bpp, 100.0 * nonZero / total, nans, maxV,
                sumR / total, sumG / total, sumB / total, cr, cg, cb, ca));
        }

        string stPath = Path.Combine(dir, "stock_color.bin");
        string ptPath = Path.Combine(dir, "rtxpt_color.bin");
        string g0Path = Path.Combine(dir, "gbuf0_albedo.bin");
        string g2Path = Path.Combine(dir, "gbuf2_specular.bin");
        if (File.Exists(stPath) && File.Exists(ptPath) && File.Exists(g0Path) && File.Exists(g2Path)) {
            byte[] st = File.ReadAllBytes(stPath);
            byte[] pt = File.ReadAllBytes(ptPath);
            byte[] g0 = File.ReadAllBytes(g0Path);
            byte[] g2 = File.ReadAllBytes(g2Path);
            int[,] pts = { {200,80}, {400,900}, {960,540}, {1200,250}, {1750,820}, {750,760}, {140,680} };
            string[] names = { "sky(200,80)", "road(400,900)", "car(960,540)", "motel(1200,250)", "rim(1750,820)", "rearRim(750,760)", "farCar(140,680)" };
            Console.WriteLine("=== Pixel Comparison (stock_color vs rtxpt_color) ===");
            for (int i = 0; i < names.Length; i++) {
                int x = pts[i, 0], y = pts[i, 1];
                int o8 = (y * 1920 + x) * 8, o4 = (y * 1920 + x) * 4;
                float sr = HalfToFloat(BitConverter.ToUInt16(st, o8));
                float sg = HalfToFloat(BitConverter.ToUInt16(st, o8 + 2));
                float sb = HalfToFloat(BitConverter.ToUInt16(st, o8 + 4));
                float pr = HalfToFloat(BitConverter.ToUInt16(pt, o8));
                float pg = HalfToFloat(BitConverter.ToUInt16(pt, o8 + 2));
                float pb = HalfToFloat(BitConverter.ToUInt16(pt, o8 + 4));
                Console.WriteLine(string.Format(
                    "{0,-16} stock=({1,7:F2},{2,7:F2},{3,7:F2}) rtxpt=({4,8:F2},{5,8:F2},{6,8:F2}) ratio={7,6:F2}x g0=({8:F2},{9:F2},{10:F2},{11:F2}) g2=({12:F2},{13:F2},{14:F2},{15:F2})",
                    names[i], sr, sg, sb, pr, pg, pb, (pr + pg + pb) / Math.Max(0.01f, sr + sg + sb),
                    g0[o4]/255f, g0[o4+1]/255f, g0[o4+2]/255f, g0[o4+3]/255f,
                    g2[o4]/255f, g2[o4+1]/255f, g2[o4+2]/255f, g2[o4+3]/255f));
            }
        }
    }
}
'@

Add-Type -TypeDefinition $code -ReferencedAssemblies System.Drawing
[RtxptV2DumpInspect]::Run((Resolve-Path $DumpDir).Path)
