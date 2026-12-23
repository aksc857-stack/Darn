# Always stages a 100% fresh copy of the requested save directly from its read-only source
# before launching Darner RTXPT v2 interactively, so GTA VI autosaves never pollute restarts.
param(
    [Parameter(Mandatory=$true)]
    [ValidateSet("car-palms", "water-deck", "bridge-water", "night-deck", "ch2-sarc0000", "ch2-sarc0001", "ch2-sarc0002", "ch2-sarc0003", "ch2-sarc0004", "ch2-sarc0005", "ch2-sarc0006", "ch2-sarc0015")]
    [string]$Scene,
    [string]$Profile = "neeat",
    [string[]]$ExtraEnv = @()
)

$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $repoRoot "target\release\darner.exe"
$gameExe   = Join-Path $gameRoot "game_scarlett_master.exe"
$playDir   = Join-Path $gameRoot (".tmp\play-" + $Scene)
$tmpData   = Join-Path $playDir "data"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

# ALWAYS wipe previous play data so autosaves (e.g. SARC0015) from earlier sessions are never loaded!
if (Test-Path $tmpData) { Remove-Item -Recurse -Force $tmpData }
New-Item -ItemType Directory -Force -Path $playDir | Out-Null

if ($Scene -in @("car-palms", "water-deck", "bridge-water")) {
    $srcDir = Join-Path $gameRoot ("rr-fixtures\" + $Scene)
    Copy-Item -Recurse -Force $srcDir $tmpData
    Write-Host ("Staged fresh fixture from: {0}" -f $srcDir)
} else {
    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    $saveSrc = if ($Scene -eq "night-deck") { Join-Path $gameRoot ".tmp\rtxpt-clean-saves" } else { $ch2Saves }
    $onlyPat = switch ($Scene) {
        "night-deck"   { "^SARC0015" }
        "ch2-sarc0000" { "^SARC0000" }
        "ch2-sarc0001" { "^SARC0001" }
        "ch2-sarc0002" { "^SARC0002" }
        "ch2-sarc0003" { "^SARC0003" }
        "ch2-sarc0004" { "^SARC0004" }
        "ch2-sarc0005" { "^SARC0005" }
        "ch2-sarc0006" { "^SARC0006" }
        "ch2-sarc0015" { "^SARC0015" }
        default        { "^SARC0003" }
    }
    Copy-Item -Recurse -Force $saveSrc $dstSave
    Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch $onlyPat } | Remove-Item -Recurse -Force
    $profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }
    Write-Host ("Staged fresh save ({0}) from: {1}" -f $onlyPat, $saveSrc)
}

$inputScript = Join-Path $playDir "auto-iis.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

# Write interactive defaults into saved menu_style.ini & settings.ini instead of locking them via env vars,
# so every option (including RTXPT v2 Mode, FPS cap, DLSS mode) stays unlocked and live-switchable in the F10/F1 menu!
$titleData = Join-Path $tmpData "7952987A"
New-Item -ItemType Directory -Force -Path $titleData | Out-Null

$menuStylePath = Join-Path $titleData "menu_style.ini"
$menuLines = if (Test-Path $menuStylePath) {
    @(Get-Content $menuStylePath | Where-Object { $_ -notmatch '^\s*rtxpt_v2_mode\s*=' })
} else {
    @("auto_offered = 1", "display_mode = borderless", "resolution_fitted = 1")
}
$menuLines += "rtxpt_v2_mode = $Profile"
$menuLines | Set-Content -Path $menuStylePath -Encoding UTF8

$settingsIniPath = Join-Path $titleData "settings.ini"
if (-not (Test-Path $settingsIniPath)) {
@"
[picture]
frame_rate = unlimited
upscaler = dlss
upscaler_mode = performance
"@ | Set-Content -Path $settingsIniPath -Encoding UTF8
} else {
    $ini = Get-Content $settingsIniPath -Raw
    $ini = $ini -replace '(?m)^\s*frame_rate\s*=.*$', 'frame_rate = unlimited'
    $ini = $ini -replace '(?m)^\s*upscaler\s*=.*$', 'upscaler = dlss'
    $ini = $ini -replace '(?m)^\s*upscaler_mode\s*=.*$', 'upscaler_mode = performance'
    $ini | Set-Content -Path $settingsIniPath -Encoding UTF8
}

$env:DARNER_HOME = $testHome
$env:DARNER_DATA_DIR = $tmpData
if (Test-Path $cacheDir) { $env:DARNER_CACHE_DIR = $cacheDir }
$env:DARNER_FIRST_START_PRELOAD = "0"
$env:DARNER_WARM_SHARED = "0"
$env:DARNER_POSTFX_GRID = "1"
$env:DARNER_RR = "1"
if (Test-Path $dlssDir) {
    $env:DARNER_DLSS_PATH = $dlssDir
    $env:DARNER_STREAMLINE_DIR = $dlssDir
}
$env:DARNER_SKIP_BINK = "1"
$env:DARNER_SKIP_TO_IIS = "1"
$env:DARNER_INPUT_SCRIPT = $inputScript
$env:DARNER_RTXPT_V2_LIVE = "1"
Remove-Item Env:DARNER_RTXPT_V2 -ErrorAction SilentlyContinue
Remove-Item Env:DARNER_RTXPT_V2_PROFILE -ErrorAction SilentlyContinue
Remove-Item Env:DARNER_FRAME_RATE -ErrorAction SilentlyContinue
Remove-Item Env:DARNER_UPSCALER -ErrorAction SilentlyContinue
Remove-Item Env:DARNER_UPSCALER_SCALE -ErrorAction SilentlyContinue

foreach ($kv in $ExtraEnv) {
    $idx = $kv.IndexOf('=')
    if ($idx -gt 0) {
        Set-Item -Path ("Env:" + $kv.Substring(0, $idx)) -Value $kv.Substring($idx + 1)
    }
}

Set-Location $gameRoot
& $darnerExe run --execute $gameExe 2>&1 | Tee-Object -FilePath (Join-Path $playDir "play.log")
