# Runs the full 9-scene RTXPT v2 live Stock-to-Reference suite and rebuilds the viewer.
param(
    [string]$Tag = "v2-all9",
    [string[]]$Scenes = @(
        "car-palms",
        "water-deck",
        "bridge-water",
        "night-deck",
        "ch2-sarc0000",
        "ch2-sarc0001",
        "ch2-sarc0002",
        "ch2-sarc0003",
        "ch2-sarc0006",
        "ch1-sarc0001",
        "ch1-sarc0010",
        "ch1-sarc0006",
        "ch1-sarc0002",
        "ch1-sarc0003",
        "ch1-sarc0005",
        "ch1-sarc0009",
        "ch1-sarc0012"
    ),
    [switch]$FreezeFrame
)

$ErrorActionPreference = "Stop"
$Scenes = @($Scenes | ForEach-Object { $_ -split ',' } | Where-Object { $_ -and $_.Trim().Length -gt 0 } | ForEach-Object { $_.Trim() })
$captureScript = Join-Path $PSScriptRoot "capture-v2-suite.ps1"
$viewerScript  = Join-Path $PSScriptRoot "build-v2-viewer.ps1"

$ok = @()
$failed = @()
for ($i = 0; $i -lt $Scenes.Count; $i++) {
    $sc = $Scenes[$i]
    Write-Host ""
    Write-Host ("==================== [{0}/{1}] {2} ====================" -f ($i + 1), $Scenes.Count, $sc)
    try {
        if ($FreezeFrame) {
            & $captureScript -Scene $sc -Tag $Tag -FreezeFrame -SkipViewerRebuild
        } else {
            & $captureScript -Scene $sc -Tag $Tag -SkipViewerRebuild
        }
        $ok += $sc
    } catch {
        Write-Host ("SCENE FAILED [{0}]: {1}" -f $sc, $_)
        $failed += $sc
    }
}

Write-Host ""
Write-Host ("=== 9-Scene Suite Finished: {0}/{1} succeeded (failed: {2}) ===" -f $ok.Count, $Scenes.Count, ($failed -join ", "))
& $viewerScript
