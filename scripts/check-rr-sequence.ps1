param(
    [Parameter(Mandatory)][string[]]$Run,
    [int[]]$CommonCrop = @(),
    [switch]$RequireCandidatePose,
    [string]$SuperResolutionControl,
    [switch]$ReverseCandidateForward,
    [switch]$MaterialGuidesOnly
)

$ErrorActionPreference = 'Stop'
$process = [Diagnostics.Process]::GetCurrentProcess()
$previousAffinity = $process.ProcessorAffinity
$previousProcessorCount = $env:DOTNET_PROCESSOR_COUNT
$process.ProcessorAffinity = [IntPtr]($previousAffinity.ToInt64() -band 0xFFFFF)
$env:DOTNET_PROCESSOR_COUNT = '2'

try {
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text.RegularExpressions;

public static class DarnerSequenceCheck {
    static readonly Regex Start = new Regex(@"sequence capture started frame=(\d+) count=(\d+) base=\[(\d+), (\d+)\] roi=\[(\d+), (\d+), (\d+), (\d+)\]");
    static readonly Regex Frame = new Regex(@"sequence frame id=(\d+) rr=(true|false) reset=(true|false).* pre_exposure=([^ ]+)");
    static readonly Regex Pose = new Regex(@"position=Some\(\[([^\]]+)\]\) forward=Some\(\[([^\]]+)\]\)");
    static readonly Regex Capture = new Regex(@"^sequence-(\d+)-([a-z-]+)-(\d+)x(\d+)\.(rgba16f|r11g11b10f|rg16f|rg32f|r16f|r32f|r32u)$");
    static readonly Regex AlphaCapture = new Regex(@"^sequence-\d+-alpha-(?:owner(?:-before-fallback|-temporal)?|ray-owners|hit-(?:before-fallback|after-fallback|temporal-input))-(\d+)x(\d+)\.(rg32bits|r32u|rg16f)$");
    static readonly HashSet<string> Colors = new HashSet<string> { "input", "before", "output", "albedo", "specular-albedo", "normals", "normal-roughness" };

    static float Number(string text) => float.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out var value)
        ? value : float.NaN;

    static float PackedFloat(uint word, int mantissaBits) {
        uint mask = (1u << mantissaBits) - 1;
        int exponent = (int)(word >> mantissaBits) & 31;
        float mantissa = (word & mask) / (float)(1 << mantissaBits);
        if (exponent == 31) return float.NaN;
        return exponent == 0 ? MathF.ScaleB(mantissa, -14) : MathF.ScaleB(1 + mantissa, exponent - 15);
    }

    static (float[] Values, byte[] Raw) Read(string path, Match match, float exposure) {
        string kind = match.Groups[2].Value, format = match.Groups[5].Value;
        bool color = Colors.Contains(kind), vector = kind == "scene-motion" || kind == "specular-motion";
        bool scalar = kind == "hit-distance" || kind == "roughness";
        int pixels = checked(int.Parse(match.Groups[3].Value) * int.Parse(match.Groups[4].Value));
        int stride = (format == "rgba16f" || format == "rg32f") ? 8 : format == "r16f" ? 2 : 4;
        if (!(color && (format == "rgba16f" || format == "r11g11b10f")
            || vector && (format == "rg16f" || format == "rg32f") || scalar && (format == "r16f" || format == "r32f")
            || kind == "specular-motion-source" && format == "r32u"))
            throw new InvalidDataException($"Unsupported capture format for {kind}: {format}");
        byte[] raw = File.ReadAllBytes(path);
        if (raw.Length != checked(pixels * stride)) throw new InvalidDataException($"Invalid capture length: {path}");
        float[] data = new float[pixels * (vector ? 2 : 1)];
        for (int i = 0, offset = 0; i < pixels; i++, offset += stride) {
            if (format == "r11g11b10f") {
                uint word = BitConverter.ToUInt32(raw, offset);
                data[i] = (0.2126f * PackedFloat(word, 6) + 0.7152f * PackedFloat(word >> 11, 6)
                    + 0.0722f * PackedFloat(word >> 22, 5)) / exposure;
                if (!float.IsFinite(data[i])) throw new InvalidDataException($"Nonfinite value: {path}");
            } else if (format == "r32u") {
                uint value = BitConverter.ToUInt32(raw, offset);
                if (value > 14) throw new InvalidDataException($"Invalid specular motion source: {path}");
                data[i] = value;
            } else if (format == "rg32f") {
                for (int c = 0; c < 2; c++) {
                    float value = BitConverter.ToSingle(raw, offset + 4 * c);
                    if (!float.IsFinite(value)) throw new InvalidDataException($"Nonfinite value: {path}");
                    data[2 * i + c] = value;
                }
            } else if (format == "r32f") {
                data[i] = BitConverter.ToSingle(raw, offset);
                if (!float.IsFinite(data[i])) throw new InvalidDataException($"Nonfinite value: {path}");
            } else {
                float luma = 0;
                for (int c = 0; c < stride / 2; c++) {
                    float value = (float)BitConverter.UInt16BitsToHalf(BitConverter.ToUInt16(raw, offset + 2 * c));
                    if (!float.IsFinite(value)) throw new InvalidDataException($"Nonfinite value: {path}");
                    if (vector) data[2 * i + c] = value;
                    else if (!color) data[i] = value;
                    else luma += value * (c == 0 ? 0.2126f : c == 1 ? 0.7152f : c == 2 ? 0.0722f : 0);
                }
                if (color) {
                    data[i] = luma / exposure;
                    if (!float.IsFinite(data[i])) throw new InvalidDataException($"Nonfinite luma: {path}");
                }
            }
        }
        return (data, raw);
    }

    static double Median(List<double> values) {
        if (values.Count == 0) return 0;
        values.Sort();
        return (values[values.Count / 2] + values[(values.Count - 1) / 2]) / 2;
    }

    static float[] Crop(float[] source, int stride, int x, int y, int width, int height, int channels) {
        if (x == 0 && y == 0 && stride == width && source.Length == width * height * channels) return source;
        var result = new float[width * height * channels];
        for (int row = 0; row < height; row++)
            Array.Copy(source, ((y + row) * stride + x) * channels,
                result, row * width * channels, width * channels);
        return result;
    }

    static (double PixelError, double AlignedError, int Samples) Residual(
        float[] current, float[] previous, float[] motion, int width, int height) {
        double pixelError = 0, alignedError = 0;
        int samples = 0;
        for (int y = 2; y < height - 2; y += 3)
            for (int x = 2; x < width - 2; x += 3) {
                int i = y * width + x;
                float px = x + motion[2 * i], py = y + motion[2 * i + 1];
                if (px < 0 || py < 0 || px >= width - 1 || py >= height - 1) continue;
                int bx = (int)px, by = (int)py, b = by * width + bx;
                float u = px - bx, v = py - by;
                float a = previous[b] + u * (previous[b + 1] - previous[b]);
                float c = previous[b + width] + u * (previous[b + width + 1] - previous[b + width]);
                alignedError += Math.Abs(current[i] - (a + v * (c - a)));
                pixelError += Math.Abs(current[i] - previous[i]);
                samples++;
            }
        return samples == 0 ? (0, 0, 0) : (pixelError / samples, alignedError / samples, samples);
    }

    public static object[] Analyze(string[] runs, int[] commonCrop, bool requireCandidatePose,
        bool hasSuperResolutionControl, bool reverseCandidateForward, bool materialGuidesOnly) {
        if (commonCrop.Length != 0 && (commonCrop.Length != 4 || commonCrop.Take(2).Any(v => v < 0)
            || commonCrop.Skip(2).Any(v => v <= 0)))
            throw new InvalidDataException("CommonCrop needs x, y, width and height in render pixels.");
        var reports = new List<object>();
        var controlPoses = new List<(long Frame, float[] Position, float[] Forward)>();
        string matchedRoi = null;
        for (int index = 0; index < runs.Length; index++) {
            string run = runs[index];
            bool sr = hasSuperResolutionControl && index == 0;
            bool candidate = requireCandidatePose && index == runs.Length - 1;
            bool expectReflectionGuides = !sr && !(materialGuidesOnly && index == runs.Length - 1);
            var frames = new Dictionary<long, (bool Rr, bool Reset, float Exposure, float[] Position, float[] Forward)>();
            Match start = null;
            long lastFrame = 0;
            bool inSequence = false;
            bool poseLogged = false;
            foreach (string line in File.ReadLines(Path.Combine(run, "stderr.txt"))) {
                if (inSequence && (line.Contains("NGX evaluate feature failed", StringComparison.OrdinalIgnoreCase)
                    || line.Contains("[sl.dlss_d] Missing DLSSDContext inputs", StringComparison.OrdinalIgnoreCase)))
                    throw new InvalidDataException($"{run}: {line.Trim()}");
                if (!line.Contains("Ray Reconstruction sequence")) continue;
                var match = Start.Match(line);
                if (match.Success) {
                    if (start != null) throw new InvalidDataException($"{run}: use one sequence per run.");
                    start = match;
                    lastFrame = long.Parse(match.Groups[1].Value) + int.Parse(match.Groups[2].Value) - 1;
                    inSequence = true;
                }
                match = Frame.Match(line);
                if (!match.Success) continue;
                var pose = Pose.Match(line);
                poseLogged |= line.Contains(" forward=");
                float[] position = pose.Success ? pose.Groups[1].Value.Split(',').Select(Number).ToArray() : null;
                float[] forward = pose.Success ? pose.Groups[2].Value.Split(',').Select(Number).ToArray() : null;
                if (position == null || position.Length != 3 || !position.All(float.IsFinite)
                    || forward.Length is < 3 or > 4 || !forward.All(float.IsFinite) || !forward.Take(3).Any(value => value != 0)) {
                    position = null;
                    forward = null;
                } else if (reverseCandidateForward && index == runs.Length - 1) {
                    for (int axis = 0; axis < 3; axis++) forward[axis] = -forward[axis];
                }
                long frame = long.Parse(match.Groups[1].Value);
                frames.Add(frame, (match.Groups[2].Value == "true",
                    match.Groups[3].Value == "true", Number(match.Groups[4].Value), position, forward));
                if (frame == lastFrame) inSequence = false;
            }
            if (start == null) throw new InvalidDataException($"{run}: no sequence start.");
            long first = long.Parse(start.Groups[1].Value);
            int count = int.Parse(start.Groups[2].Value);
            int[] dimensions = Enumerable.Range(3, 6).Select(i => int.Parse(start.Groups[i].Value)).ToArray();
            int sourceWidth = dimensions[4], sourceHeight = dimensions[5];
            int x = 0, y = 0, width = sourceWidth, height = sourceHeight;
            if (commonCrop.Length == 4) {
                x = commonCrop[0] - dimensions[2]; y = commonCrop[1] - dimensions[3];
                width = commonCrop[2]; height = commonCrop[3];
                if (x < 0 || y < 0 || (long)x + width > sourceWidth || (long)y + height > sourceHeight)
                    throw new InvalidDataException($"{run}: capture does not cover the common crop.");
            }
            string roi = string.Join(",", dimensions.Take(2).Concat(
                commonCrop.Length == 4 ? commonCrop : dimensions.Skip(2)));
            var files = new Dictionary<(long, string), (string Path, Match Match)>();
            foreach (string path in Directory.EnumerateFiles(Path.Combine(run, "frames"), "sequence-*")) {
                string name = Path.GetFileName(path);
                Match alpha = AlphaCapture.Match(name);
                if (alpha.Success) {
                    long pixels = long.Parse(alpha.Groups[1].Value) * long.Parse(alpha.Groups[2].Value);
                    int stride = alpha.Groups[3].Value == "rg32bits" ? 8 : 4;
                    if (pixels == 0 || new FileInfo(path).Length != checked(pixels * stride))
                        throw new InvalidDataException($"Invalid alpha capture size: {path}");
                    continue;
                }
                Match match = Capture.Match(name);
                if (!match.Success) throw new InvalidDataException($"Unknown sequence file: {path}");
                files.Add((long.Parse(match.Groups[1].Value), match.Groups[2].Value), (path, match));
            }
            int scale = 0, poseHoles = 0, poseGap = 0, guideHoles = 0, guideGap = 0, hitFrames = 0, motionFrames = 0, resetFrames = 0;
            int motionPanFrames = 0;
            long peakPanFrame = 0;
            double peakPan = 0, peakPixelP90 = 0;
            bool requireAlbedo = !sr && (candidate || !expectReflectionGuides
                || files.Keys.Any(key => key.Item2 == "albedo" || key.Item2 == "specular-albedo"));
            long surfaceHitSamples = 0, environmentHitSamples = 0;
            int surfaceHitFrames = 0;
            var hitMedians = new List<double>();
            var pan = new List<double>();
            var inputError = new List<double>(); var beforeAlignment = new List<double>();
            var outputError = new List<double>(); var reflectionError = new List<double>();
            var posePairs = new List<object>(); var unmatchedPose = new List<long>();
            float[] previousInput = null, previousOutput = null;
            byte[] previousInputRaw = null, previousOutputRaw = null;
            for (long id = first; id < first + count; id++) {
                if (!frames.TryGetValue(id, out var metadata) || metadata.Rr == sr)
                    throw new InvalidDataException($"{run}, frame {id}: expected completed {(sr ? "SR" : "RR")} evaluation.");
                if (!float.IsFinite(metadata.Exposure) || metadata.Exposure <= 0)
                    throw new InvalidDataException($"{run}, frame {id}: invalid exposure.");
                if (poseLogged || candidate || hasSuperResolutionControl && requireCandidatePose) {
                    poseGap = metadata.Position != null ? 0 : poseGap + 1;
                    poseHoles += metadata.Position != null ? 0 : 1;
                    if (poseGap > 2) throw new InvalidDataException($"{run}, frame {id}: camera pose gap exceeds two frames.");
                }
                if (sr && metadata.Position != null)
                    controlPoses.Add((id, metadata.Position, metadata.Forward));
                if (hasSuperResolutionControl && !sr) {
                    long controlFrame = 0;
                    double bestAngle = 0, bestDistance = 0, bestScore = double.PositiveInfinity;
                    if (metadata.Position != null) foreach (var control in controlPoses) {
                        double distance = 0, dot = 0, lengthA = 0, lengthB = 0;
                        for (int axis = 0; axis < 3; axis++) {
                            double displacement = metadata.Position[axis] - control.Position[axis];
                            double a = metadata.Forward[axis], b = control.Forward[axis];
                            distance += displacement * displacement;
                            dot += a * b; lengthA += a * a; lengthB += b * b;
                        }
                        distance = Math.Sqrt(distance);
                        double angle = Math.Acos(Math.Clamp(dot / Math.Sqrt(lengthA * lengthB), -1.0, 1.0)) * 180 / Math.PI;
                        double score = angle + 3 * distance;
                        if (distance > 0.03 || angle > 0.10 || score >= bestScore) continue;
                        controlFrame = control.Frame;
                        bestAngle = angle; bestDistance = distance; bestScore = score;
                    }
                    if (double.IsFinite(bestScore))
                        posePairs.Add(new { Frame = id, ControlFrame = controlFrame, AngleDegrees = bestAngle, Distance = bestDistance });
                    else
                        unmatchedPose.Add(id);
                }
                var data = new Dictionary<string, float[]>();
                byte[] inputRaw = null, beforeRaw = null, outputRaw = null;
                foreach (string kind in new[] { "input", "before", "output", "scene-motion", "albedo", "specular-albedo",
                    "normal-roughness", "normals", "roughness", "specular-motion", "specular-motion-source", "hit-distance" }) {
                    if (!files.TryGetValue((id, kind), out var file)) continue;
                    int w = int.Parse(file.Match.Groups[3].Value), h = int.Parse(file.Match.Groups[4].Value);
                    bool output = kind == "before" || kind == "output";
                    if (output && scale == 0) scale = w / sourceWidth;
                    int expected = output ? scale : 1;
                    if (expected < 1 || w != sourceWidth * expected || h != sourceHeight * expected)
                        throw new InvalidDataException($"{run}, frame {id}: crop size differs for {kind}.");
                    var decoded = Read(file.Path, file.Match, metadata.Exposure);
                    data[kind] = decoded.Values;
                    if (kind == "before") beforeRaw = decoded.Raw;
                    if (kind == "output") outputRaw = decoded.Raw;
                    if (kind == "input") inputRaw = decoded.Raw;
                }
                if (!data.TryGetValue("input", out var input) || beforeRaw == null
                    || !data.TryGetValue("output", out var outputColor) || !data.TryGetValue("scene-motion", out var scene)
                    || !sr && !(data.ContainsKey("normal-roughness") || data.ContainsKey("normals") && data.ContainsKey("roughness"))
                    || requireAlbedo && (!data.ContainsKey("albedo") || !data.ContainsKey("specular-albedo")))
                    throw new InvalidDataException($"{run}, frame {id}: required capture is missing.");
                if (outputRaw.Length != beforeRaw.Length)
                    throw new InvalidDataException($"{run}, frame {id}: destination and output formats differ.");
                int pixelBytes = outputRaw.Length / checked(sourceWidth * sourceHeight * scale * scale);
                int rowBytes = sourceWidth * scale * pixelBytes;
                bool wroteCrop = false;
                for (int row = y * scale; row < (y + height) * scale && !wroteCrop; row++) {
                    int offset = row * rowBytes + x * scale * pixelBytes;
                    int length = width * scale * pixelBytes;
                    wroteCrop = !outputRaw.AsSpan(offset, length).SequenceEqual(beforeRaw.AsSpan(offset, length));
                }
                if (!wroteCrop)
                    throw new InvalidDataException($"{run}, frame {id}: RR output equals the destination before evaluation in the matched crop.");
                input = Crop(input, sourceWidth, x, y, width, height, 1);
                scene = Crop(scene, sourceWidth, x, y, width, height, 2);
                outputColor = Crop(outputColor, sourceWidth * scale, x * scale, y * scale, width * scale, height * scale, 1);
                float[] outputLuma = new float[width * height];
                for (int row = 0; row < height; row++) for (int column = 0; column < width; column++) {
                    double luma = 0;
                    for (int dy = 0; dy < scale; dy++) for (int dx = 0; dx < scale; dx++)
                        luma += outputColor[(row * scale + dy) * width * scale + column * scale + dx];
                    outputLuma[row * width + column] = (float)(luma / (scale * scale));
                }
                if (previousOutputRaw != null && outputRaw.AsSpan().SequenceEqual(previousOutputRaw)
                    && !inputRaw.AsSpan().SequenceEqual(previousInputRaw))
                    throw new InvalidDataException($"{run}, frame {id}: RR output repeats with a changed input.");
                bool hasMotion = data.TryGetValue("specular-motion", out var reflection);
                if (data.ContainsKey("specular-motion-source") && !hasMotion)
                    throw new InvalidDataException($"{run}, frame {id}: specular motion source has no bound vector.");
                bool hasHit = false;
                if (!expectReflectionGuides && (hasMotion || data.ContainsKey("hit-distance")))
                    throw new InvalidDataException($"{run}, frame {id}: unexpected reflection guide in control.");
                if (data.TryGetValue("hit-distance", out var hit)) {
                    var distances = Crop(hit, sourceWidth, x, y, width, height, 1);
                    if (distances.Any(value => value < 0))
                        throw new InvalidDataException($"{run}, frame {id}: the hit guide contains a negative distance.");
                    int environment = distances.Count(value => value == 65504f || value == float.MaxValue);
                    environmentHitSamples += environment;
                    var surface = distances.Where(value => value > 0 && value != 65504f && value != float.MaxValue).ToArray();
                    hasHit = surface.Length != 0 || environment != 0;
                    if (surface.Length > 0) {
                        Array.Sort(surface);
                        surfaceHitFrames++;
                        surfaceHitSamples += surface.Length;
                        hitMedians.Add(((double)surface[surface.Length / 2] + surface[(surface.Length - 1) / 2]) / 2);
                    }
                }
                if (hasMotion) reflection = Crop(reflection, sourceWidth, x, y, width, height, 2);
                guideGap = !expectReflectionGuides || hasMotion || hasHit ? 0 : guideGap + 1;
                guideHoles += !expectReflectionGuides || hasMotion || hasHit ? 0 : 1;
                motionFrames += hasMotion ? 1 : 0;
                hitFrames += hasHit ? 1 : 0;
                resetFrames += metadata.Reset ? 1 : 0;
                if (guideGap > 2) throw new InvalidDataException($"{run}, frame {id}: reflection guide gap exceeds two frames.");
                var vx = new List<double>();
                var vy = new List<double>();
                for (int i = 0; i < scene.Length; i += 74) {
                    vx.Add(scene[i]); vy.Add(scene[i + 1]);
                }
                double dxMedian = Median(vx), dyMedian = Median(vy);
                double coherentMotion = Math.Sqrt(dxMedian * dxMedian + dyMedian * dyMedian);
                if (previousInput != null && !metadata.Reset && coherentMotion >= 0.30) {
                    var source = Residual(input, previousInput, scene, width, height);
                    var result = Residual(outputLuma, previousOutput, scene, width, height);
                    if (result.Samples == 0) throw new InvalidDataException($"{run}, frame {id}: motion leaves the crop.");
                    if (coherentMotion > peakPan) {
                        peakPan = coherentMotion;
                        peakPanFrame = id;
                        var magnitudes = new List<double>();
                        for (int i = 0; i < scene.Length; i += 74) {
                            double vxSample = scene[i], vySample = scene[i + 1];
                            magnitudes.Add(Math.Sqrt(vxSample * vxSample + vySample * vySample));
                        }
                        magnitudes.Sort();
                        peakPixelP90 = magnitudes[(int)Math.Floor(0.90 * (magnitudes.Count - 1))];
                    }
                    pan.Add(coherentMotion);
                    inputError.Add(source.AlignedError);
                    beforeAlignment.Add(result.PixelError);
                    outputError.Add(result.AlignedError);
                    if (hasMotion && reflection.Count(value => Math.Abs(value) > 0.05f) >= width * height / 100) {
                        motionPanFrames++;
                        var reflected = Residual(outputLuma, previousOutput, reflection, width, height);
                        if (reflected.Samples > 0) reflectionError.Add(reflected.AlignedError);
                    }
                }
                previousInput = input;
                previousOutput = outputLuma;
                previousInputRaw = inputRaw;
                previousOutputRaw = outputRaw;
            }
            if (guideHoles * 20 > count || poseHoles * 20 > count)
                throw new InvalidDataException($"{run}: reflection guide or camera pose is missing in over 5% of frames.");
            if (pan.Count < 5) throw new InvalidDataException($"{run}: fewer than five adjacent panning frames.");
            if (motionFrames > count / 2 && motionPanFrames < 5)
                throw new InvalidDataException($"{run}: specular motion has fewer than five active panning frames.");
            string region = $"{roi},{scale}";
            if (matchedRoi != null && matchedRoi != region)
                throw new InvalidDataException($"{run}: render size, crop or output scale differs.");
            matchedRoi = region;
            reports.Add(new {
                Run = run, Mode = sr ? "SR" : "RR", ReflectionGuidesRequired = expectReflectionGuides,
                FirstFrame = first, Frames = count, OutputWrites = count,
                RenderAndCrop = roi, OutputScale = scale,
                CameraPoseLogged = poseLogged, CameraHoles = poseHoles, GuideHoles = guideHoles, Resets = resetFrames,
                HitFrames = hitFrames, SurfaceHitFrames = surfaceHitFrames,
                SurfaceHitCoveragePercent = 100.0 * surfaceHitSamples / ((long)count * width * height),
                EnvironmentHitCoveragePercent = 100.0 * environmentHitSamples / ((long)count * width * height),
                MedianFrameSurfaceHitDistance = hitMedians.Count > 0 ? (double?)Median(hitMedians) : null,
                MotionFrames = motionFrames, PanPairs = pan.Count, SpecularMotionPanPairs = motionPanFrames,
                MedianPanPixels = Median(pan), PeakPanFrame = peakPanFrame, PeakPanPixels = peakPan,
                PeakPanPixelP90 = peakPixelP90, InputSceneAlignedLumaError = Median(inputError),
                OutputUnalignedLumaError = Median(beforeAlignment), OutputSceneAlignedLumaError = Median(outputError),
                OutputSpecularAlignedLumaError = reflectionError.Count > 0 ? (double?)Median(reflectionError) : null,
                PosePairs = posePairs, UnmatchedPoseFrames = unmatchedPose
            });
        }
        return reports.ToArray();
    }
}
'@

$allRuns = if ($SuperResolutionControl) { @($SuperResolutionControl) + $Run } else { $Run }
$paths = @($allRuns | ForEach-Object { (Resolve-Path -LiteralPath $_).Path })
if ($SuperResolutionControl -and $RequireCandidatePose) {
    foreach ($path in $paths) {
        $marker = Join-Path $path 'camera.tape.done'
        if (!(Test-Path -LiteralPath $marker -PathType Leaf)) { throw "Missing completed camera replay in $path" }
        $done = Get-Content -Raw -LiteralPath $marker | ConvertFrom-Json
        if ($null -eq $done.yaw -or ![double]::IsFinite($done.yaw) -or $null -eq $done.sweep -or
            ![double]::IsFinite($done.sweep) -or [math]::Abs($done.sweep) -lt 0.1 -or $done.samples -lt 5) {
            throw "Incomplete camera sweep in $marker"
        }
    }
}
[DarnerSequenceCheck]::Analyze(
    $paths, $CommonCrop, $RequireCandidatePose.IsPresent, [bool]$SuperResolutionControl, $ReverseCandidateForward.IsPresent,
    $MaterialGuidesOnly.IsPresent
) | ConvertTo-Json -AsArray -Depth 4
} finally {
    $env:DOTNET_PROCESSOR_COUNT = $previousProcessorCount
    $process.ProcessorAffinity = $previousAffinity
}
