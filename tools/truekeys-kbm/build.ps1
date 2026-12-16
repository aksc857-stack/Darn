#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$OutDir = (Join-Path $PSScriptRoot 'dist\truekeys-kbm'),
    [string]$OfficialZip,
    [switch]$SkipOfficial
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($OutDir)) { throw 'OutDir is empty' }
if (-not [IO.Path]::IsPathRooted($OutDir)) { $OutDir = Join-Path (Get-Location).Path $OutDir }
$OutDir = [IO.Path]::GetFullPath($OutDir)
$sourceDir = $PSScriptRoot
$releaseUrl = 'https://github.com/FiveNine/truekeys/releases/download/v0.5.2/truekeys-0.5.2-windows.zip'
$zipHash = '21E37BF870FC0165CCBC5699D61FB36391C9F2A971F9324008293352552C73B7'
$installerHash = 'CE28C28BB1ED2DBF0F3AAA1DFF4B94DC8DA5BE0B96BC3E41CDDD1C3431031962'
$dllHash = '60FDE579C5A2B7540BEC883C79323C69C034DC9CE3788BF27F12D8E8D6233CA9'

function Assert-Sha256 {
    param([string]$Path, [string]$Expected, [string]$Label)
    if (-not (Test-Path -LiteralPath $Path)) { throw "$Label missing: $Path" }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
    if ($actual -ne $Expected) {
        throw "$Label SHA-256 mismatch: got $actual, expected $Expected"
    }
    Write-Host "verified $Label ($($actual.Substring(0, 16))...)"
}

function Remove-TempTree {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return }
    try {
        Add-Type -AssemblyName Microsoft.VisualBasic -ErrorAction Stop
        [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($Path, 'OnlyErrorDialogs', 'SendToRecycleBin')
    } catch {
        # Leave the temporary directory in place rather than hard-deleting it.
        Write-Warning "Could not recycle temp dir $Path; left in place"
    }
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
foreach ($name in @('安装说明.txt', '一键安装.cmd', '一键卸载.cmd')) {
    Copy-Item -LiteralPath (Join-Path $sourceDir $name) -Destination (Join-Path $OutDir $name) -Force
}

$cscCandidates = @(
    (Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'),
    (Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe')
)
$csc = $cscCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $csc) { throw 'Could not find .NET Framework 4.x csc.exe' }
$editorOut = Join-Path $OutDir 'TrueKeys-改键工具.exe'
Write-Host "compiling TrueKeysEditor.cs -> $editorOut"
$cscArgs = @(
    '/nologo', '/target:winexe', '/codepage:65001', '/optimize+',
    "/out:$editorOut",
    '/r:System.Windows.Forms.dll', '/r:System.Drawing.dll',
    (Join-Path $sourceDir 'TrueKeysEditor.cs')
)
& $csc @cscArgs
if ($LASTEXITCODE -ne 0) { throw "csc.exe failed with exit code $LASTEXITCODE" }

if ($SkipOfficial) {
    Write-Warning 'SkipOfficial set: official truekeys-installer.exe / truekeys.dll were not staged.'
    return
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ('truekeys-kbm-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $zipPath = $OfficialZip
    if ([string]::IsNullOrWhiteSpace($zipPath)) {
        $zipPath = Join-Path $tmp 'truekeys-0.5.2-windows.zip'
        Write-Host "downloading $releaseUrl"
        Invoke-WebRequest -Uri $releaseUrl -OutFile $zipPath -UseBasicParsing
    }
    if (-not (Test-Path -LiteralPath $zipPath)) { throw "Official zip not found: $zipPath" }
    Assert-Sha256 -Path $zipPath -Expected $zipHash -Label 'truekeys-0.5.2-windows.zip'

    $extractDir = Join-Path $tmp 'official'
    Expand-Archive -LiteralPath $zipPath -DestinationPath $extractDir -Force
    $files = @(Get-ChildItem -LiteralPath $extractDir -Recurse -File)
    foreach ($item in @(
        @{ Name = 'truekeys-installer.exe'; Hash = $installerHash },
        @{ Name = 'truekeys.dll'; Hash = $dllHash }
    )) {
        $found = $files | Where-Object { $_.Name -eq $item.Name } | Select-Object -First 1
        if (-not $found) { throw "Official zip is missing $($item.Name)" }
        Assert-Sha256 -Path $found.FullName -Expected $item.Hash -Label $item.Name
        Copy-Item -LiteralPath $found.FullName -Destination (Join-Path $OutDir $item.Name) -Force
    }
    foreach ($name in @('LICENSE.txt', 'THIRD-PARTY.txt')) {
        $found = $files | Where-Object { $_.Name -eq $name } | Select-Object -First 1
        if ($found) { Copy-Item -LiteralPath $found.FullName -Destination (Join-Path $OutDir $name) -Force }
    }
} finally {
    Remove-TempTree -Path $tmp
}

Write-Host "package ready: $OutDir"
Get-ChildItem -LiteralPath $OutDir -File | Sort-Object Name | ForEach-Object {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash
    Write-Host ("{0}  {1}  {2}" -f $hash.Substring(0, 16), $_.Length, $_.Name)
}