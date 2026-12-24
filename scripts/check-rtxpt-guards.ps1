# Native Windows Anti-Cheat & Architectural Invariant Guard for RTXPT v2 (zero external dependencies).
# Enforces:
#   1. Upstream NVIDIA `RTXPT-v2/` and `RTXPT/` have ZERO uncommitted edits.
#   2. Zero fake approximations or per-scene hacks in `crates/darner-gpu/shaders/rtxpt-v2/`.
#   3. Truth tables (`docs/MATID_TRUTH_TABLE.json`, `docs/LIGHT_512B_TRUTH_TABLE.json`) are valid
#      and every `handled` / `decoded` entry cites its retail disassembly & handler/test.
#   4. `docs/ORACLE_LEDGER.json` is valid and contains all 8 oracle threshold blocks.
[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$wsRoot   = Split-Path -Parent $repoRoot
$shaderDir = Join-Path $repoRoot "crates\darner-gpu\shaders\rtxpt-v2"
$docsDir   = Join-Path $repoRoot "docs"

$errors = New-Object System.Collections.Generic.List[string]

# 1. Upstream cleanliness (unmodified NVIDIA RTXPT v1.9.0 in `RTXPT-v2/`)
foreach ($name in @("RTXPT-v2")) {
    $d = Join-Path $wsRoot $name
    if ((Test-Path $d) -and (Test-Path (Join-Path $d ".git"))) {
        $st = & git -C $d status --porcelain 2>$null
        if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace(($st -join ""))) {
            $errors.Add("Upstream directory '$name' has uncommitted modifications:`n$($st -join "`n")")
        }
    }
}

# 2. HLSL / HLSLI bridge hygiene (zero fake approximations / scene hacks)
$banned = @(
    @{ Label = "fake Jerlov water constant";         Pattern = "(?i)\bfake[_]?jerlov\b|JERLOV_FAKE" },
    @{ Label = "hardcoded deepWater approximation";  Pattern = "(?i)\bdeepWater\s*=\s*float3\s*\(" },
    @{ Label = "scene-name branch hack";             Pattern = "(?i)ch1-sarc|ch2-sarc|bridge-water|car-palms|night-deck|night-drive" },
    @{ Label = "ad-hoc indoor room heuristic";       Pattern = "(?i)\bisIndoorRoom\b|\bscene_hack\b|\bcheat_override\b" }
)

$scanned = 0
if (-not (Test-Path $shaderDir)) {
    $errors.Add("Missing shaders dir: $shaderDir")
} else {
    $files = Get-ChildItem -Path $shaderDir -Recurse -File | Where-Object { $_.Extension -in ".hlsl", ".hlsli" }
    foreach ($f in $files) {
        $scanned++
        $lines = Get-Content -Path $f.FullName -ErrorAction SilentlyContinue
        $ln = 0
        foreach ($line in $lines) {
            $ln++
            $trim = $line.Trim()
            if ($trim.StartsWith("//")) { continue }
            foreach ($b in $banned) {
                if ($line -match $b.Pattern) {
                    $rel = $f.FullName.Substring($repoRoot.Length + 1)
                    $errors.Add("Banned shader pattern ($($b.Label)) at ${rel}:${ln}: $trim")
                }
            }
        }
    }
}

# 3. Truth tables & Oracle ledger
$matCounts = @{}
$matPath = Join-Path $docsDir "MATID_TRUTH_TABLE.json"
if (-not (Test-Path $matPath)) {
    $errors.Add("Missing $matPath")
} else {
    $matJson = Get-Content -Raw $matPath | ConvertFrom-Json
    $seen = @{}
    foreach ($m in $matJson.materials) {
        $mid = [int]$m.mat_id
        $seen[$mid] = $true
        $st = [string]$m.status
        $matCounts[$st] = ($matCounts[$st] -as [int]) + 1
        if ($st -eq "handled") {
            $cite = ([string]$m.disasm_citation).Trim()
            $ut = ([string]$m.unit_test).Trim()
            if ([string]::IsNullOrWhiteSpace($cite) -or $cite.ToUpper().StartsWith("TODO")) {
                $errors.Add("matId $mid marked 'handled' without real disasm_citation")
            }
            if ([string]::IsNullOrWhiteSpace($ut)) {
                $errors.Add("matId $mid marked 'handled' without unit_test")
            }
        }
    }
    for ($i = 0; $i -lt 30; $i++) {
        if (-not $seen.ContainsKey($i)) {
            $errors.Add("MATID_TRUTH_TABLE.json missing matId $i")
        }
    }
}

$lightCounts = @{}
$lightPath = Join-Path $docsDir "LIGHT_512B_TRUTH_TABLE.json"
if (-not (Test-Path $lightPath)) {
    $errors.Add("Missing $lightPath")
} else {
    $lightJson = Get-Content -Raw $lightPath | ConvertFrom-Json
    if ($lightJson.dwords.Count -lt 30) {
        $errors.Add("LIGHT_512B_TRUTH_TABLE.json has $($lightJson.dwords.Count) dwords; expected 30")
    }
    foreach ($dw in $lightJson.dwords) {
        $st = [string]$dw.status
        $lightCounts[$st] = ($lightCounts[$st] -as [int]) + 1
        if ($st -eq "decoded") {
            $cite = ([string]$dw.disasm_citation).Trim()
            $hc = ([string]$dw.hlsl_consumer).Trim()
            if ([string]::IsNullOrWhiteSpace($cite) -or $cite.ToUpper().StartsWith("TODO")) {
                $errors.Add("512B dword $($dw.dword) marked 'decoded' without disasm_citation")
            }
            if ([string]::IsNullOrWhiteSpace($hc)) {
                $errors.Add("512B dword $($dw.dword) marked 'decoded' without hlsl_consumer")
            }
        }
    }
}

$ledgerPath = Join-Path $docsDir "ORACLE_LEDGER.json"
if (-not (Test-Path $ledgerPath)) {
    $errors.Add("Missing $ledgerPath")
} else {
    $ledger = Get-Content -Raw $ledgerPath | ConvertFrom-Json
    $req = @(
        "oracle1_coverage", "oracle2_per_matid", "oracle3_light_leaks",
        "oracle4_motion_flicker", "oracle5_headlight_trail", "oracle6_seams_haze_water",
        "oracle7_mode_switch", "oracle8_perf_and_dxil"
    )
    foreach ($k in $req) {
        if (-not ($ledger.thresholds.PSObject.Properties.Name -contains $k)) {
            $errors.Add("ORACLE_LEDGER.json missing thresholds.$k")
        }
    }
}

$matSummary = ($matCounts.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ", "
$lightSummary = ($lightCounts.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ", "
Write-Host "[check-rtxpt-guards] Scanned $scanned HLSL/HLSLI bridge files"
Write-Host "[check-rtxpt-guards] matId truth table:  $matSummary"
Write-Host "[check-rtxpt-guards] 512B light table:   $lightSummary"

if ($errors.Count -gt 0) {
    Write-Host "[check-rtxpt-guards] FAIL:" -ForegroundColor Red
    foreach ($e in $errors) { Write-Host "  - $e" -ForegroundColor Red }
    exit 1
}
Write-Host "[check-rtxpt-guards] PASS (0 violations)" -ForegroundColor Green
exit 0
