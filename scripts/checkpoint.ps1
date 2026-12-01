param(
    [Parameter(Mandatory)][string]$Root,
    [Parameter(Mandatory)][ValidateSet('capture','restore','hold','release','status')][string]$Action,
    [string]$Name = '',
    [ValidateRange(1,120)][int]$TimeoutSeconds = 15
)
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path -LiteralPath $Root).ProviderPath
if ($Action -in @('capture','restore','hold') -and $Name -notmatch '^[A-Za-z0-9_-]{1,64}$') {
    throw 'A checkpoint name must contain 1-64 letters, digits, hyphens or underscores.'
}
$requestId = [Guid]::NewGuid().ToString('N')
$temporary = Join-Path $Root ($requestId + '.request')
$command = "$requestId $Action $Name".Trim()
[IO.File]::WriteAllText($temporary, $command, [Text.UTF8Encoding]::new($false))
Move-Item -LiteralPath $temporary -Destination (Join-Path $Root 'command.txt') -Force
$timer = [Diagnostics.Stopwatch]::StartNew()
while ($timer.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
    $response = Get-Content -LiteralPath (Join-Path $Root 'response.txt') -Raw -ErrorAction SilentlyContinue
    if (-not $response -or -not $response.StartsWith($requestId + ' ')) {
        $response = Get-Content -LiteralPath (Join-Path $Root 'responses.log') -Tail 64 -ErrorAction SilentlyContinue |
            Where-Object { $_.StartsWith($requestId + ' ') } | Select-Object -Last 1
    }
    if ($response -and $response.StartsWith($requestId + ' ')) {
        if ($response.StartsWith($requestId + ' error ')) { throw $response }
        Write-Output $response
        return
    }
    Start-Sleep -Milliseconds 100
}
throw "Checkpoint request $requestId was not acknowledged. Check that the matching game process has reached the on-foot scene and has DARNER_CHECKPOINT_DIR set to this folder."
