param(
    [Parameter(Mandatory)][string[]]$Run,
    [Parameter(Mandatory)][string]$Output,
    [string]$CropFile,
    [long]$CpuMask = 0xFFFFF
)

$ErrorActionPreference = 'Stop'
$shell = [Diagnostics.Process]::GetCurrentProcess()
$originalAffinity = $shell.ProcessorAffinity
$originalPriority = $shell.PriorityClass
try {
    if ($CpuMask -gt 0) {
        $allowedAffinity = $originalAffinity.ToInt64() -band $CpuMask
        if (!$allowedAffinity) { throw 'The requested CPU mask has no processors available to this shell.' }
        $shell.ProcessorAffinity = [IntPtr]$allowedAffinity
        $shell.PriorityClass = 'BelowNormal'
        if ($shell.ProcessorAffinity.ToInt64() -ne $allowedAffinity) { throw 'The comparison affinity differs from the requested mask.' }
    }
    Add-Type -AssemblyName System.Drawing
    $rows = foreach ($path in $Run) {
        $directory = Get-Item -LiteralPath $path
        $shots = @{}
        $csv = Join-Path $directory.FullName 'shots.csv'
        if (Test-Path -LiteralPath $csv) {
            foreach ($shot in (Import-Csv -LiteralPath $csv)) { $shots[$shot.shot] = $shot }
        }
        [pscustomobject]@{ Directory = $directory; Shots = $shots }
    }
    $outputPath = (New-Item -Path $Output -ItemType Directory -Force).FullName
    $groups = [ordered]@{
        'views' = @('00-before-turn', '01-static', '02-pan-start', '03-pan-mid', '04-pan-end', '05-static-after-pan')
        'debug-pose' = @('05-static-after-pan','debug-00-before-hotkeys','debug-00-after-f11','rr-01','rr-10')
        'debug-1' = @('rr-01','rr-02','rr-03','rr-04','rr-05')
        'debug-2' = @('rr-06','rr-07','rr-08','rr-09','rr-10')
        'lighting' = @('window', 'shade-facade', 'shade-pavement', 'sunlit-trees')
    }
    $extraDebugSteps = @($rows | ForEach-Object { $_.Shots.Keys } | Where-Object { $_ -match '^rr-1[1-6]$' } | Sort-Object -Unique)
    if ($extraDebugSteps.Count) { $groups['debug-extra'] = $extraDebugSteps }
    $crops = @{
        'window' = 777, 20, 183, 368
        'shade-facade' = 249, 21, 107, 108
        'shade-pavement' = 13, 455, 106, 63
        'sunlit-trees' = 6, 0, 129, 77
    }
    $registeredCrops = if ($CropFile) { Get-Content -Raw -LiteralPath $CropFile | ConvertFrom-Json -AsHashtable } else { @{} }
    $font = [Drawing.Font]::new('Segoe UI', 11)
    try {
        foreach ($group in $groups.Keys) {
            $groupRows = if ($group -like 'debug-*') {
                @($rows | Where-Object { @($_.Shots.Keys -like 'rr-*').Count })
            } else { $rows }
            if (!$groupRows) { continue }
            $columns = $groups[$group]
            $width = 336
            $height = if ($group -eq 'lighting') { 274 } else { 216 }
            $sheet = [Drawing.Bitmap]::new($width * $columns.Count, $height * $groupRows.Count)
            $draw = [Drawing.Graphics]::FromImage($sheet)
            try {
                $draw.Clear([Drawing.Color]::FromArgb(24, 25, 28))
                $draw.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                for ($y = 0; $y -lt $groupRows.Count; $y++) {
                    $row = $groupRows[$y]
                    $rowCrop = $registeredCrops[$row.Directory.Name]
                    for ($x = 0; $x -lt $columns.Count; $x++) {
                        $column = $columns[$x]
                        $shot = if ($group -eq 'lighting') {
                            if ($rowCrop -and $rowCrop.shot) { $rowCrop.shot } else { '01-static' }
                        } else { $column }
                        if ($shot -match '^rr-\d\d$' -and !$row.Shots.ContainsKey($shot)) {
                            $legacyShot = $row.Shots.Keys | Where-Object { $_ -like "$shot-*" } | Select-Object -First 1
                            if ($legacyShot) { $shot = $legacyShot }
                        }
                        $testName = $row.Directory.Name -replace '-\d{8}-\d{6}-\d{3}$'
                        if (!$row.Shots.ContainsKey($shot)) {
                            $draw.DrawString("$testName  $column", $font, [Drawing.Brushes]::White, $x * $width + 4, $y * $height + 4)
                            $draw.DrawString('No capture', $font, [Drawing.Brushes]::LightGray, $x * $width + 4, $y * $height + 29)
                            continue
                        }
                        $path = Join-Path $row.Directory.FullName "shots/$shot.png"
                        $source = [Drawing.Image]::FromFile($path)
                        try {
                            $label = '{0}  {1}  #{2}' -f $testName, $column, $row.Shots[$shot].frame
                            $draw.DrawString($label, $font, [Drawing.Brushes]::White, $x * $width + 4, $y * $height + 4)
                            $src = [Drawing.RectangleF]::new(0, 0, $source.Width, $source.Height)
                            if ($group -eq 'lighting') {
                                $cx,$cy,$cw,$ch = if ($rowCrop -and $rowCrop[$column]) { $rowCrop[$column] } else { $crops[$column] }
                                $src = [Drawing.RectangleF]::new($cx*$source.Width/960, $cy*$source.Height/540, $cw*$source.Width/960, $ch*$source.Height/540)
                            }
                            $scale = [Math]::Min(($width - 4) / $src.Width, ($height - 28) / $src.Height)
                            $destination = [Drawing.RectangleF]::new($x * $width + 2, $y * $height + 25, $src.Width * $scale, $src.Height * $scale)
                            $draw.DrawImage($source, $destination, $src, [Drawing.GraphicsUnit]::Pixel)
                        } finally { $source.Dispose() }
                    }
                }
                $sheet.Save((Join-Path $outputPath "$group.jpg"), [Drawing.Imaging.ImageFormat]::Jpeg)
            } finally { $draw.Dispose(); $sheet.Dispose() }
        }
    } finally { $font.Dispose() }
} finally {
    if ($CpuMask -gt 0) {
        try { $shell.ProcessorAffinity = $originalAffinity } finally { $shell.PriorityClass = $originalPriority }
    }
}
