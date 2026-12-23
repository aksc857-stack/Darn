# Local HTTP server for the clean RTXPT v2 Comparison & Feedback Web UI.
# Serves `Game\.tmp` on http://127.0.0.1:8765/rtxpt-viewer/index.html with live `/api/feedback` persistence.
param(
    [int]$Port = 8765,
    [string]$RootDir = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes\Game\.tmp"
)

$ErrorActionPreference = "Stop"
$viewerDir = Join-Path $RootDir "rtxpt-viewer"
$feedbackPath = Join-Path $viewerDir "feedback.json"
New-Item -ItemType Directory -Force -Path $viewerDir | Out-Null
if (-not (Test-Path $feedbackPath)) {
    '{"version":2,"updatedAt":"","notes":{}}' | Set-Content -Path $feedbackPath -Encoding UTF8
}

$mime = @{
    ".html" = "text/html; charset=utf-8"
    ".js"   = "application/javascript; charset=utf-8"
    ".json" = "application/json; charset=utf-8"
    ".css"  = "text/css; charset=utf-8"
    ".png"  = "image/png"
    ".jpg"  = "image/jpeg"
    ".svg"  = "image/svg+xml"
    ".txt"  = "text/plain; charset=utf-8"
    ".log"  = "text/plain; charset=utf-8"
    ".md"   = "text/markdown; charset=utf-8"
}

$listener = New-Object System.Net.HttpListener
$prefix = "http://127.0.0.1:$Port/"
$listener.Prefixes.Add($prefix)
$listener.Start()
Write-Host "RTXPT v2 Viewer listening on ${prefix}rtxpt-viewer/index.html"
Write-Host "Feedback JSON: $feedbackPath"

try {
    while ($listener.IsListening) {
        $ctx = $listener.GetContext()
        $req = $ctx.Request
        $res = $ctx.Response
        try {
            $urlPath = [Uri]::UnescapeDataString($req.Url.AbsolutePath)

            if ($urlPath -eq "/api/feedback") {
                $res.Headers.Add("Cache-Control", "no-store")
                if ($req.HttpMethod -eq "GET") {
                    $bytes = [System.IO.File]::ReadAllBytes($feedbackPath)
                    $res.ContentType = "application/json; charset=utf-8"
                    $res.ContentLength64 = $bytes.Length
                    $res.OutputStream.Write($bytes, 0, $bytes.Length)
                } elseif ($req.HttpMethod -eq "POST") {
                    $reader = New-Object System.IO.StreamReader($req.InputStream, [System.Text.Encoding]::UTF8)
                    $body = $reader.ReadToEnd()
                    $reader.Close()
                    $parsed = $body | ConvertFrom-Json
                    [System.IO.File]::WriteAllText($feedbackPath, $body, (New-Object System.Text.UTF8Encoding($false)))

                    $mdPath = Join-Path $viewerDir "feedback.md"
                    $md = New-Object System.Collections.Generic.List[string]
                    $md.Add("# RTXPT v2 Visual Feedback")
                    $md.Add("")
                    $md.Add("_Updated: $($parsed.updatedAt)_")
                    $md.Add("")
                    if ($parsed.notes) {
                        foreach ($prop in $parsed.notes.PSObject.Properties) {
                            $key = $prop.Name
                            $val = $prop.Value
                            $hasComment = $val.comment -and $val.comment.Trim().Length -gt 0
                            $hasStatus = $val.status -and $val.status.Trim().Length -gt 0
                            $hasBoxes = $val.boxes -and $val.boxes.Count -gt 0
                            if (-not ($hasComment -or $hasStatus -or $hasBoxes)) { continue }
                            $tag = if ($hasStatus) { "**[$($val.status.ToUpper())]** " } else { "" }
                            $md.Add("## $key")
                            if ($hasComment -or $hasStatus) {
                                $md.Add("- $tag$($val.comment)")
                            }
                            if ($hasBoxes) {
                                $i = 1
                                foreach ($b in $val.boxes) {
                                    $md.Add("  - Pin #$i (mode=`$($b.mode)`, layer=`$($b.layer)`, x=$($b.x), y=$($b.y), w=$($b.w), h=$($b.h)): $($b.note)")
                                    $i++
                                }
                            }
                            $md.Add("")
                        }
                    }
                    [System.IO.File]::WriteAllText($mdPath, ($md -join "`n"), (New-Object System.Text.UTF8Encoding($false)))

                    $okBytes = [System.Text.Encoding]::UTF8.GetBytes('{"ok":true}')
                    $res.ContentType = "application/json; charset=utf-8"
                    $res.ContentLength64 = $okBytes.Length
                    $res.OutputStream.Write($okBytes, 0, $okBytes.Length)
                } else {
                    $res.StatusCode = 405
                }
                $res.OutputStream.Close()
                continue
            }

            if ($urlPath -eq "/" -or $urlPath -eq "/rtxpt-viewer" -or $urlPath -eq "/rtxpt-viewer/") {
                $urlPath = "/rtxpt-viewer/index.html"
            }

            $rel = $urlPath.TrimStart('/') -replace '/', '\'
            $full = [System.IO.Path]::GetFullPath((Join-Path $RootDir $rel))
            $rootFull = [System.IO.Path]::GetFullPath($RootDir)
            if (-not $full.StartsWith($rootFull, [System.StringComparison]::OrdinalIgnoreCase) -or -not (Test-Path $full -PathType Leaf)) {
                $res.StatusCode = 404
                $msg = [System.Text.Encoding]::UTF8.GetBytes("404 Not Found: $urlPath")
                $res.OutputStream.Write($msg, 0, $msg.Length)
                $res.OutputStream.Close()
                continue
            }

            $ext = [System.IO.Path]::GetExtension($full).ToLowerInvariant()
            $res.ContentType = if ($mime.ContainsKey($ext)) { $mime[$ext] } else { "application/octet-stream" }
            if ($ext -in @(".html", ".js", ".json", ".md")) {
                $res.Headers.Add("Cache-Control", "no-store")
            }
            $fs = [System.IO.File]::OpenRead($full)
            try {
                $res.ContentLength64 = $fs.Length
                $fs.CopyTo($res.OutputStream)
            } finally {
                $fs.Close()
            }
            $res.OutputStream.Close()
        } catch {
            try {
                $res.StatusCode = 500
                $errBytes = [System.Text.Encoding]::UTF8.GetBytes("Error: $($_.Exception.Message)")
                $res.OutputStream.Write($errBytes, 0, $errBytes.Length)
                $res.OutputStream.Close()
            } catch {}
        }
    }
} finally {
    $listener.Stop()
}
