param(
    [ValidateSet('sync', 'check', 'test', 'clippy', 'fmt', 'build', 'verify')]
    [string]$Action = 'verify'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

# Prefer an existing user configuration; the D: fallback is this machine's installation.
if (-not $env:CARGO_HOME -and (Test-Path 'D:\Development\Rust\cargo')) {
    $env:CARGO_HOME = 'D:\Development\Rust\cargo'
    if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = 'D:\Development\Rust\rustup' }
}
$cargo = if ($env:CARGO_HOME) { Join-Path $env:CARGO_HOME 'bin\cargo.exe' } else { 'cargo.exe' }
if (-not (Get-Command $cargo -ErrorAction SilentlyContinue)) { throw 'Rust was not found. Install Rust MSVC or set CARGO_HOME/RUSTUP_HOME.' }

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path $vswhere)) { throw 'Visual Studio Build Tools (C++) was not found.' }
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'The MSVC x64 C++ toolset was not found.' }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
$command = '"' + $vcvars + '" >nul && set'
& $env:ComSpec /d /s /c $command | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { [Environment]::SetEnvironmentVariable($matches[1], $matches[2], 'Process') }
}
if ($LASTEXITCODE -ne 0) { throw 'MSVC environment initialization failed.' }

function Run-Cargo([string[]]$Arguments) {
    & $cargo @Arguments
    if ($LASTEXITCODE -ne 0) { throw "cargo $($Arguments -join ' ') failed ($LASTEXITCODE)." }
}
Push-Location $root
try {
    switch ($Action) {
        # The only action that may rewrite Cargo.lock; run it after editing Cargo.toml.
        'sync' { Run-Cargo @('check', '--all-targets') }
        'check' { Run-Cargo @('check', '--all-targets', '--locked') }
        'test' { Run-Cargo @('test', '--locked') }
        'clippy' { Run-Cargo @('clippy', '--all-targets', '--locked', '--', '-D', 'warnings') }
        'fmt' { Run-Cargo @('fmt', '--all', '--', '--check') }
        'build' { Run-Cargo @('build', '--release', '--locked') }
        'verify' {
            Run-Cargo @('fmt', '--all', '--', '--check')
            Run-Cargo @('clippy', '--all-targets', '--locked', '--', '-D', 'warnings')
            Run-Cargo @('test', '--locked')
            Run-Cargo @('build', '--release', '--locked')
        }
    }
} finally { Pop-Location }
