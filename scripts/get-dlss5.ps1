# Fetches the DLSS 5 neural rendering files (about 158 MB) into dlss5-sdk here (git-ignored), where `play`
# and the pass look for them: the community host bridge dlssnr_host.dll, and the neural rendering runtime
# nvngx_dlssnr.dll for this PC's card (30, 40 or 50 series).
#
# These are NOT NVIDIA's release files and are NOT part of this repository. They are community builds
# published at github.com/JDui/GUI-DLSS5 and are fetched here at your request from that project, under
# whatever terms it sets. Nothing of them is redistributed with Darner. SOURCE.txt beside them records the
# commit and each file's SHA-256, so what arrived can be checked later.
param(
    [string]$Tag = '68415a9b9d2b3cafa45b970af81872058dffb614',
    # Another folder for them than dlss5-sdk here (`darner get-dlss5` names one under %LOCALAPPDATA%\darner).
    [string]$To = '',
    # Which runtime to fetch: the card's own series, or a named one.
    [ValidateSet('auto', '50', '40', '30')][string]$Card = 'auto',
    [switch]$SkipCheck
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest's progress bar makes it many times slower
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$sdk = if ($To) { $To } else { Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'dlss5-sdk' }
New-Item -ItemType Directory -Force $sdk | Out-Null
$repo = 'JDui/GUI-DLSS5'
# The files are kept out of the tree (Git LFS): this address serves their bytes, the tree's does not.
$pinned = '68415a9b9d2b3cafa45b970af81872058dffb614'
$commit = $Tag
$mirror = $null
if ($env:DARNER_NVIDIA_MIRROR) {
    if (![Uri]::TryCreate($env:DARNER_NVIDIA_MIRROR, [UriKind]::Absolute, [ref]$mirror) -or
        $mirror.Scheme -ne 'https' -or !$mirror.Host -or $mirror.UserInfo -or $mirror.Query -or $mirror.Fragment) {
        throw 'DARNER_NVIDIA_MIRROR must be an HTTPS base URL without credentials, a query or a fragment.'
    }
    if ($Tag -ne $pinned -or $SkipCheck) {
        throw 'DARNER_NVIDIA_MIRROR requires the bundled DLSS 5 version and SHA-256 verification.'
    }
}
if ($commit -notmatch '^[a-fA-F0-9]{40}$') {
    $commit = (Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/$repo/commits/$Tag").sha
}
$base = if ($mirror) {
    Write-Host "  Downloading from mirror $($mirror.Authority). Clear DARNER_NVIDIA_MIRROR to use GitHub."
    "$($mirror.AbsoluteUri.TrimEnd('/'))/dlss5/$commit"
} else {
    "https://media.githubusercontent.com/media/$repo/$commit"
}

# Add only complete, contiguous ranges to the existing partial file.
function Add-FileRanges([string]$Url, [string]$Part, [long]$Length) {
    $start = if ([IO.File]::Exists($Part)) { (Get-Item -LiteralPath $Part).Length } else { 0 }
    if ($Length - $start -lt 32MB) { return }
    $count = 8
    $span = [long][Math]::Ceiling(($Length - $start) / $count)
    $pieces = @()
    $argsForCurl = @('--parallel', '--parallel-immediate', '--parallel-max', "$count", '--fail-early')
    for ($i = 0; $start -lt $Length; $i++) {
        $end = [Math]::Min($start + $span, $Length) - 1
        $file = "$Part.range-$i"
        $bytes = $end + 1 - $start
        $pieces += @{ Index = $i; File = $file; Bytes = $bytes }
        if ($i -gt 0) { $argsForCurl += '--next' }
        $argsForCurl += @('--location', '--globoff', '--proto', '=https', '--proto-redir', '=https', '--fail',
            '--connect-timeout', '20', '--max-time', '1200', '--speed-limit', '1024', '--speed-time', '90',
            '--max-filesize', "$bytes", '--range', "$start-$end", '--output', $file, '--write-out', "$i %{http_code}\n", $Url)
        $start = $end + 1
    }
    try {
        Write-Host "  Downloading on $($pieces.Count) connections ..."
        $codes = @(& curl.exe @argsForCurl)
        foreach ($piece in $pieces) {
            if ($codes -notcontains "$($piece.Index) 206" -or !(Test-Path -LiteralPath $piece.File -PathType Leaf) -or
                (Get-Item -LiteralPath $piece.File).Length -ne $piece.Bytes) {
                Write-Host '  Parallel download ended before completion. Continuing on one connection.'
                break
            }
            $out = [IO.File]::Open($Part, 'Append', 'Write', 'None')
            try {
                $in = [IO.File]::OpenRead($piece.File)
                try { $in.CopyTo($out) } finally { $in.Dispose() }
            } finally { $out.Dispose() }
        }
    } finally {
        foreach ($piece in $pieces) {
            Remove-Item -LiteralPath $piece.File -Force -ErrorAction SilentlyContinue
        }
    }
}

# One file from a URL, with curl's progress line where Windows has curl (it has since Windows 10 1803).
function Get-File([string]$Url, [string]$To, [long]$Length) {
    if (Test-Path -LiteralPath $To -PathType Leaf) { return }
    $part = "$To.part"
    $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
    if ($curl) { Add-FileRanges $Url $part $Length }
    # A transfer can stop after writing its last byte. Verify that part below.
    if ($Length -gt 0 -and [IO.File]::Exists($part) -and (Get-Item -LiteralPath $part).Length -eq $Length) {
        Move-Item -LiteralPath $part -Destination $To
        return
    }
    if ($curl) {
        & curl.exe --location --globoff --proto '=https' --proto-redir '=https' --fail --progress-bar --show-error --connect-timeout 20 --max-time 1200 --speed-limit 1024 --speed-time 90 --continue-at - --output $part -- $Url
        if ($LASTEXITCODE -in 33, 36) { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue }
        if ($LASTEXITCODE -ne 0) { throw "could not get $Url; retry the launch to continue" }
    } else {
        Invoke-WebRequest -Uri $Url -OutFile $part -UseBasicParsing -TimeoutSec 1200 -ErrorAction Stop
    }
    Move-Item -LiteralPath $part -Destination $To
}

# The card's series from its name: "NVIDIA GeForce RTX 5070 Ti" is 50, "RTX 4090" 40, "RTX 3080" 30.
function Get-Card {
    $names = @()
    try { $names = (Get-CimInstance -ClassName Win32_VideoController -ErrorAction Stop).Name } catch { }
    if (-not $names) {
        try {
            $names = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*' -Name DriverDesc -ErrorAction SilentlyContinue |
                ForEach-Object { $_.DriverDesc })
        } catch { }
    }
    foreach ($name in $names) {
        if ($name -match 'RTX\s*([345])0\d0') { return $matches[1] + '0' }
    }
    ''
}

if ($Card -eq 'auto') {
    $Card = Get-Card
    if (-not $Card) {
        throw 'Could not identify a supported RTX 30, 40 or 50 series card. Select the correct runtime explicitly with -Card 30, 40 or 50.'
    }
}
$runtime = switch ($Card) { '40' { 'nvngx_dlssnr_40.dll' } '30' { 'nvngx_dlssnr_30.dll' } default { 'nvngx_dlssnr.dll' } }
Write-Host "DLSS 5 neural rendering, RTX $Card series: $runtime (about 158 MB) and dlssnr_host.dll (about 53 KB)."
$expected = @{
    'dlssnr_host.dll' = '9ec879388e573bebbf7886dccbdc885641d945420fdf4bb80bac6c657094160c'
    'nvngx_dlssnr.dll' = 'e16bcf15e16e13f527491cdf7845b2fe6521a738d8f7c9c721866a8496e1fc8e'
    'nvngx_dlssnr_40.dll' = 'ceb6432f6fbdf44d886014bcd47241932bf8b67439feef9bbdd0961436662650'
    'nvngx_dlssnr_30.dll' = 'f8c6ca1d27faaa82bbb6fdc26889622aa42098ec551346b7c99dade2ff93902d'
}
$lock = [IO.File]::Open((Join-Path $sdk 'install.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
$stage = Join-Path $sdk "download-$commit-$Card"
try {
    [void][IO.Directory]::CreateDirectory($stage)
    foreach ($name in @('dlssnr_host.dll', $runtime)) {
        $file = Join-Path $stage $name
        $length = if ($commit -ne $pinned) { 0 } elseif ($name -eq 'dlssnr_host.dll') { 54272 } else { 165840496 }
        Get-File "$base/$name" $file $length
        if (-not $SkipCheck) {
            if ($commit -ne $pinned) {
                $meta = Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/$repo/contents/${name}?ref=$commit"
                $blob = Invoke-RestMethod -UseBasicParsing $meta.git_url
                $pointer = [Text.Encoding]::ASCII.GetString([Convert]::FromBase64String($blob.content))
                if ($pointer -notmatch '(?m)^oid sha256:([0-9a-f]{64})\s*$') { throw "Missing LFS checksum for $name" }
                $expected[$name] = $Matches[1]
            }
            if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $expected[$name]) {
                Remove-Item -LiteralPath $file -Force
                throw "SHA-256 mismatch: $name; discarded the download. Retry the launch."
            }
        }
    }
    foreach ($entry in @(@($runtime, 'nvngx_dlssnr.dll'), @('dlssnr_host.dll', 'dlssnr_host.dll'))) {
        $source = Join-Path $stage $entry[0]
        $dest = Join-Path $sdk $entry[1]
        if ([IO.File]::Exists($dest)) { [IO.File]::Replace($source, $dest, [System.Management.Automation.Language.NullString]::Value) } else { [IO.File]::Move($source, $dest) }
    }
    $lines = @(
        "DLSS 5 neural rendering files, fetched by darner get-dlss5",
        "from github.com/$repo (community builds, not NVIDIA's release files, not part of Darner)",
        "commit: $commit",
        "runtime: $runtime for RTX $Card series, saved here as nvngx_dlssnr.dll",
        ""
    )
    foreach ($name in 'dlssnr_host.dll', 'nvngx_dlssnr.dll') {
        $file = Join-Path $sdk $name
        $lines += ("{0}  {1}  {2} bytes" -f (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLower(), $name, (Get-Item -LiteralPath $file).Length)
    }
    [IO.File]::WriteAllLines((Join-Path $sdk 'SOURCE.txt'), $lines, (New-Object Text.UTF8Encoding $false))
    Write-Host "In $sdk (SOURCE.txt beside them has the commit and the hashes)."
} finally {
    if ([IO.Directory]::Exists($stage) -and ![IO.Directory]::GetFileSystemEntries($stage).Length) { [IO.Directory]::Delete($stage) }
    $lock.Dispose()
}
