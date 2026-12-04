# Fetches the DLSS 5 neural rendering files (about 158 MB) into dlss5-sdk here (git-ignored), where `play`
# and the pass look for them: the community host bridge dlssnr_host.dll, and the neural rendering runtime
# nvngx_dlssnr.dll for this PC's card (30, 40 or 50 series).
#
# These are NOT NVIDIA's release files and are NOT part of this repository. They are community builds
# published at github.com/JDui/GUI-DLSS5 and are fetched here at your request from that project, under
# whatever terms it sets. Nothing of them is redistributed with Darner. SOURCE.txt beside them records the
# commit and each file's SHA-256, so what arrived can be checked later.
param(
    [string]$Tag = 'main',
    # Another folder for them than dlss5-sdk here (`darner get-dlss5` names one under %LOCALAPPDATA%\darner).
    [string]$To = '',
    # Which runtime to fetch: the card's own series, or a named one.
    [ValidateSet('auto', '50', '40', '30')][string]$Card = 'auto',
    # Skip the checks below (only if a file fails one for a reason you have looked into).
    [switch]$SkipCheck
)
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest's progress bar makes it many times slower
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$sdk = if ($To) { $To } else { Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'dlss5-sdk' }
New-Item -ItemType Directory -Force $sdk | Out-Null
$repo = 'JDui/GUI-DLSS5'
# The files are kept out of the tree (Git LFS): this address serves their bytes, the tree's does not.
$base = "https://media.githubusercontent.com/media/$repo/$Tag"

# One file from a URL, with curl's progress line where Windows has curl (it has since Windows 10 1803).
function Get-File([string]$Url, [string]$To) {
    New-Item -ItemType Directory -Force (Split-Path $To) | Out-Null
    $part = "$To.part"
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $Url
        if ($LASTEXITCODE -ne 0) { Remove-Item $part -ErrorAction SilentlyContinue; throw "could not get $Url" }
    } else {
        Invoke-WebRequest -Uri $Url -OutFile $part -UseBasicParsing -ErrorAction Stop
    }
    Move-Item $part $To -Force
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
        if ($name -match 'RTX\s*(\d)0\d0') { return $matches[1] + '0' }
    }
    ''
}

if ($Card -eq 'auto') {
    $Card = Get-Card
    if (-not $Card) {
        Write-Host "Could not tell which RTX series this PC has; fetching the 50 series runtime (name another with -Card 40 or -Card 30)."
        $Card = '50'
    }
}
$runtime = switch ($Card) { '40' { 'nvngx_dlssnr_40.dll' } '30' { 'nvngx_dlssnr_30.dll' } default { 'nvngx_dlssnr.dll' } }
Write-Host "DLSS 5 neural rendering, RTX $Card series: $runtime (about 158 MB) and dlssnr_host.dll (about 53 KB)."
Get-File "$base/dlssnr_host.dll" (Join-Path $sdk 'dlssnr_host.dll')
# Saved under the name the bridge asks the driver for: a 40 or 30 series copy is the same file renamed.
Get-File "$base/$runtime" (Join-Path $sdk 'nvngx_dlssnr.dll')

if (-not $SkipCheck) {
    foreach ($want in @(@('dlssnr_host.dll', 20000), @('nvngx_dlssnr.dll', 60000000))) {
        $file = Join-Path $sdk $want[0]
        if (!(Test-Path -LiteralPath $file -PathType Leaf)) { throw "$($want[0]) did not arrive" }
        $head = New-Object byte[] 2
        $stream = [IO.File]::OpenRead($file)
        try { $null = $stream.Read($head, 0, 2) } finally { $stream.Close() }
        if ($head[0] -ne 0x4D -or $head[1] -ne 0x5A) {
            Remove-Item -LiteralPath $file -Force
            throw "$($want[0]) is not a Windows DLL (a Git LFS pointer, or an error page); removed it"
        }
        $size = (Get-Item -LiteralPath $file).Length
        if ($size -lt $want[1]) {
            Remove-Item -LiteralPath $file -Force
            throw "$($want[0]) is $size bytes, too small; removed it"
        }
    }
}

$commit = ''
try {
    $commit = (Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/$repo/commits/$Tag").sha
} catch { }
$lines = @(
    "DLSS 5 neural rendering files, fetched by darner get-dlss5",
    "from github.com/$repo (community builds, not NVIDIA's release files, not part of Darner)",
    "commit: $commit",
    "runtime: $runtime for RTX $Card series, saved here as nvngx_dlssnr.dll",
    ""
)
foreach ($name in 'dlssnr_host.dll', 'nvngx_dlssnr.dll') {
    $file = Join-Path $sdk $name
    if (Test-Path -LiteralPath $file) {
        $lines += ("{0}  {1}  {2} bytes" -f (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLower(), $name, (Get-Item -LiteralPath $file).Length)
    }
}
[IO.File]::WriteAllLines((Join-Path $sdk 'SOURCE.txt'), $lines, (New-Object Text.UTF8Encoding $false))
Write-Host "In $sdk (SOURCE.txt beside them has the commit and the hashes)."
