param(
    [Parameter(Mandatory = $true)][string]$PreviousExe,
    [Parameter(Mandatory = $true)][string]$UpdatedExe
)
$ErrorActionPreference = 'Stop'
if (Get-Process -Name 'winmoos*' -ErrorAction SilentlyContinue) { throw 'Exit existing winMoos processes before the isolated upgrade test.' }
# A renamed executable still shares the real backend's per-user singleton.
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$existing = $null
try { $existing = [Threading.Mutex]::OpenExisting("Local\winMoos-$sid-v1") }
catch [Threading.WaitHandleCannotBeOpenedException] { }
if ($existing) {
    $existing.Dispose()
    throw 'An existing backend holds the singleton; leave the daily instance untouched.'
}
$PreviousExe = (Resolve-Path $PreviousExe).Path
$UpdatedExe = (Resolve-Path $UpdatedExe).Path
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root ('target\upgrade-' + [DateTime]::Now.ToString('yyyyMMdd-HHmmss-fff'))
New-Item -ItemType Directory -Path $out | Out-Null
$install = Join-Path $out 'install'
New-Item -ItemType Directory -Path $install | Out-Null
$exe = Join-Path $install 'winMoos.exe'
Copy-Item -LiteralPath $PreviousExe -Destination $exe
$previousAppData = $env:APPDATA
$env:APPDATA = Join-Path $out 'profile'
$configDir = Join-Path $env:APPDATA 'winMoos'
New-Item -ItemType Directory -Path $configDir | Out-Null
$config = Join-Path $configDir 'config.json'
[IO.File]::WriteAllText($config, '{"enabled":false,"speed_mul":0.85,"autostart":false}', [Text.UTF8Encoding]::new($false))
$hash = (Get-FileHash -LiteralPath $config -Algorithm SHA256).Hash
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$autostart = (Get-ItemProperty -Path $runKey -Name winMoos -ErrorAction SilentlyContinue).winMoos
$backend = $null

function Read-Status([string]$Name) {
    $stdout = Join-Path $out "$Name.json"
    $process = Start-Process $exe -ArgumentList '--status' -RedirectStandardOutput $stdout -RedirectStandardError (Join-Path $out "$Name.err") -PassThru
    if (-not $process.WaitForExit(5000)) { throw 'Status command timed out.' }
    if ($process.ExitCode -ne 0) { throw 'Status command failed.' }
    $response = Get-Content -LiteralPath $stdout -Raw | ConvertFrom-Json
    if (-not $response.ok -or $response.config.enabled -or $response.config.autostart -or $response.config.speed_mul -ne 0.85) {
        throw 'Expected preserved disabled configuration without autostart.'
    }
}
function Stop-Backend {
    $process = Start-Process $exe -ArgumentList '--shutdown' -RedirectStandardOutput (Join-Path $out ('shutdown-' + [Guid]::NewGuid().ToString('N') + '.json')) -PassThru
    if (-not $process.WaitForExit(5000) -or $process.ExitCode -ne 0) { throw 'Shutdown command failed.' }
    if (-not $backend.WaitForExit(5000)) { throw 'Backend has not exited; do not replace a running executable.' }
}
try {
    $backend = Start-Process $exe -ArgumentList '--background' -PassThru
    Start-Sleep -Milliseconds 1000
    if ($backend.HasExited) { throw 'Previous backend exited unexpectedly.' }
    Read-Status 'before'
    Stop-Backend
    $backend = $null
    if ((Get-FileHash -LiteralPath $config -Algorithm SHA256).Hash -ne $hash) { throw 'Previous backend modified the test configuration.' }
    Copy-Item -LiteralPath $UpdatedExe -Destination $exe -Force
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne (Get-FileHash -LiteralPath $UpdatedExe -Algorithm SHA256).Hash) { throw 'Replacement hash mismatch.' }
    $versionFile = Join-Path $out 'version.txt'
    $version = Start-Process $exe -ArgumentList '--version' -RedirectStandardOutput $versionFile -RedirectStandardError (Join-Path $out 'version.err') -PassThru
    if (-not $version.WaitForExit(5000) -or $version.ExitCode -ne 0) { throw 'Updated version command failed.' }
    $backend = Start-Process $exe -ArgumentList '--background' -PassThru
    Start-Sleep -Milliseconds 1000
    if ($backend.HasExited) { throw 'Updated backend exited unexpectedly.' }
    Read-Status 'after'
    Stop-Backend
    $backend = $null
    if ((Get-FileHash -LiteralPath $config -Algorithm SHA256).Hash -ne $hash) { throw 'Upgrade modified the configuration.' }
    $afterAutostart = (Get-ItemProperty -Path $runKey -Name winMoos -ErrorAction SilentlyContinue).winMoos
    if ($afterAutostart -ne $autostart) { throw 'Autostart registry value changed.' }
    [pscustomobject]@{ result = 'PASS'; version = (Get-Content -LiteralPath $versionFile -Raw).Trim(); note = 'Isolated fixed-path replacement; configuration hash preserved, smoothing disabled, autostart unchanged.'; output = $out } | ConvertTo-Json | Tee-Object -FilePath (Join-Path $out 'result.json')
} finally {
    if ($backend -and -not $backend.HasExited) {
        $stop = Start-Process $exe -ArgumentList '--shutdown' -PassThru
        $stop.WaitForExit(3000) | Out-Null
        $backend.WaitForExit(3000) | Out-Null
    }
    $env:APPDATA = $previousAppData
}
