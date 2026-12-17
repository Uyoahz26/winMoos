param(
    [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release\winmoos.exe')
)
$ErrorActionPreference = 'Stop'
if (Get-Process -Name 'winmoos*' -ErrorAction SilentlyContinue) { throw 'Exit existing winMoos processes before running the isolated smoke test.' }
# A renamed executable still shares the real backend's per-user singleton.
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$existing = $null
try { $existing = [Threading.Mutex]::OpenExisting("Local\winMoos-$sid-v1") }
catch [Threading.WaitHandleCannotBeOpenedException] { }
if ($existing) {
    $existing.Dispose()
    throw 'An existing backend holds the singleton; leave the daily instance untouched.'
}

function Request-Runtime($Message) {
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', "winMoos-$sid-v1", [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::Asynchronous)
    try {
        $pipe.Connect(1800)
        $pipe.ReadMode = [IO.Pipes.PipeTransmissionMode]::Message
        $json = $Message | ConvertTo-Json -Depth 8 -Compress
        $data = [Text.Encoding]::UTF8.GetBytes($json)
        $pipe.Write($data,0,$data.Length)
        $buffer = [byte[]]::new(65537)
        $read = $pipe.ReadAsync($buffer,0,$buffer.Length)
        if (-not $read.Wait(2200)) { throw 'IPC test read timed out.' }
        if ($read.Result -gt 65536) { throw 'IPC test response oversized.' }
        return [Text.Encoding]::UTF8.GetString($buffer,0,$read.Result) | ConvertFrom-Json
    } finally { $pipe.Dispose() }
}

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class WinMoosSmoke {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left,Top,Right,Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X,Y; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT rect);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT rect);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT point);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
}
'@
[WinMoosSmoke]::SetThreadDpiAwarenessContext([IntPtr](-4)) | Out-Null
$Exe = (Resolve-Path $Exe).Path
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root ('target\smoke-' + [DateTime]::Now.ToString('yyyyMMdd-HHmmss-fff'))
New-Item -ItemType Directory -Path $out | Out-Null
$previousAppData = $env:APPDATA
$env:APPDATA = Join-Path $out 'profile'
New-Item -ItemType Directory -Path $env:APPDATA | Out-Null
$backend = $null
$ui = $null
try {
    $backend = Start-Process $Exe -ArgumentList '--background' -PassThru
    Start-Sleep -Milliseconds 1000
    if ($backend.HasExited) { throw "Backend exited ($($backend.ExitCode))." }
    $statusFile = Join-Path $out 'status.json'
    $status = Start-Process $Exe -ArgumentList '--status' -RedirectStandardOutput $statusFile -RedirectStandardError (Join-Path $out 'status.err') -PassThru -Wait
    if ($status.ExitCode -ne 0) { throw 'Status IPC failed.' }
    $response = Get-Content -Raw $statusFile | ConvertFrom-Json
    if (-not $response.ok -or $response.config.enabled) { throw 'Expected healthy disabled backend in isolated profile.' }
    $candidate = $response.config
    $candidate.speed_mul = 0.85
    $applied = Request-Runtime @{ Apply = $candidate }
    if (-not $applied.ok -or $applied.config.speed_mul -ne 0.85 -or $applied.config.enabled) { throw 'Disabled configuration apply roundtrip failed.' }
    $candidate.smooth_time_ms = -100
    $rejected = Request-Runtime @{ Apply = $candidate }
    if ($rejected.ok -or $rejected.config.smooth_time_ms -lt 0) { throw 'Invalid configuration was accepted.' }
    $onDisk = Get-Content -Raw (Join-Path $env:APPDATA 'winMoos\config.json') | ConvertFrom-Json
    if ($onDisk.enabled -or $onDisk.speed_mul -ne 0.85 -or $onDisk.smooth_time_ms -lt 0) { throw 'Invalid configuration changed persisted settings.' }
    $snapshots = @()
    for ($cycle = 1; $cycle -le 3; $cycle++) {
        $theme = (Request-Runtime 'GetStatus').config
        $theme.follow_system = $false
        $theme.dark_mode = ($cycle -ge 2)
        $themeApplied = Request-Runtime @{ Apply = $theme }
        if (-not $themeApplied.ok) { throw 'Theme configuration apply failed.' }
        $ui = Start-Process $Exe -ArgumentList '--settings' -PassThru
        $deadline = [DateTime]::Now.AddSeconds(20)
        do {
            Start-Sleep -Milliseconds 200
            $ui.Refresh()
            if ($ui.HasExited) { throw "Settings exited early ($($ui.ExitCode))." }
        } until ($ui.MainWindowHandle -ne [IntPtr]::Zero -or [DateTime]::Now -gt $deadline)
        if ($ui.MainWindowHandle -eq [IntPtr]::Zero) { throw 'Settings window did not appear.' }
        Start-Sleep -Milliseconds 1000
        $ui.Refresh(); $backend.Refresh()
        [WinMoosSmoke]::SetForegroundWindow($ui.MainWindowHandle) | Out-Null
        Start-Sleep -Milliseconds 300
        $rect = New-Object WinMoosSmoke+RECT
        $origin = New-Object WinMoosSmoke+POINT
        if (-not [WinMoosSmoke]::GetClientRect($ui.MainWindowHandle, [ref]$rect) -or -not [WinMoosSmoke]::ClientToScreen($ui.MainWindowHandle, [ref]$origin)) { throw 'Cannot read own client bounds.' }
        # Capture our own window, not unrelated content overlapping it.
        $window = New-Object WinMoosSmoke+RECT
        [WinMoosSmoke]::GetWindowRect($ui.MainWindowHandle, [ref]$window) | Out-Null
        $image = [Drawing.Bitmap]::new(($window.Right-$window.Left),($window.Bottom-$window.Top))
        $graphics = [Drawing.Graphics]::FromImage($image)
        try {
            $hdc = $graphics.GetHdc()
            try { $printed = [WinMoosSmoke]::PrintWindow($ui.MainWindowHandle,$hdc,2) }
            finally { $graphics.ReleaseHdc($hdc) }
            if (-not $printed) { throw 'Own-window screenshot failed.' }
            $crop = [Drawing.Rectangle]::new(($origin.X-$window.Left),($origin.Y-$window.Top),$rect.Right,$rect.Bottom)
            $client = $image.Clone($crop,$image.PixelFormat)
            try { $client.Save((Join-Path $out "settings-$cycle.png"),[Drawing.Imaging.ImageFormat]::Png) }
            finally { $client.Dispose() }
        } finally { $graphics.Dispose(); $image.Dispose() }
        $snapshots += [pscustomobject]@{ cycle=$cycle; backendPrivateMB=[math]::Round($backend.PrivateMemorySize64/1MB,2); backendWorkingSetMB=[math]::Round($backend.WorkingSet64/1MB,2); backendHandles=$backend.HandleCount; settingsPrivateMB=[math]::Round($ui.PrivateMemorySize64/1MB,2); settingsWorkingSetMB=[math]::Round($ui.WorkingSet64/1MB,2) }
        [WinMoosSmoke]::PostMessage($ui.MainWindowHandle,0x0010,[IntPtr]::Zero,[IntPtr]::Zero) | Out-Null
        if (-not $ui.WaitForExit(5000)) { throw 'Settings did not close cleanly.' }
        $ui = $null
        Start-Sleep -Milliseconds 300
        $backend.Refresh()
        if ($backend.HasExited) { throw 'Closing settings stopped the backend.' }
    }
    $backend.Refresh()
    $cpuStart = $backend.TotalProcessorTime.TotalMilliseconds
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Milliseconds 2000
    $backend.Refresh()
    $cpuPercent = ($backend.TotalProcessorTime.TotalMilliseconds-$cpuStart)/$watch.Elapsed.TotalMilliseconds*100/[Environment]::ProcessorCount
    $shutdown = Start-Process $Exe -ArgumentList '--shutdown' -RedirectStandardOutput (Join-Path $out 'shutdown.json') -RedirectStandardError (Join-Path $out 'shutdown.err') -PassThru -Wait
    if ($shutdown.ExitCode -ne 0) { throw 'Shutdown IPC failed.' }
    if (-not $backend.WaitForExit(5000)) { throw 'Backend did not exit cleanly.' }
    [pscustomobject]@{ result='PASS'; note='Isolated profile, no scrolling injected, smoothing never enabled. Short smoke test, not a leak soak test.'; idleCpuPercent=[math]::Round($cpuPercent,3); cycles=$snapshots; output=$out } | ConvertTo-Json -Depth 5 | Tee-Object -FilePath (Join-Path $out 'result.json')
} finally {
    if ($ui -and -not $ui.HasExited) { $ui.CloseMainWindow() | Out-Null; $ui.WaitForExit(3000) | Out-Null }
    if ($backend -and -not $backend.HasExited) {
        $stop = Start-Process $Exe -ArgumentList '--shutdown' -PassThru
        $stop.WaitForExit(3000) | Out-Null
        $backend.WaitForExit(3000) | Out-Null
    }
    $env:APPDATA = $previousAppData
}
