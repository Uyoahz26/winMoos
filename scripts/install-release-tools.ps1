# Downloads only to a versioned user tool cache. Does not modify PATH or the Rust installation.
[CmdletBinding()]
param([string]$CacheRoot = (Join-Path $env:LOCALAPPDATA 'winMoos\release-tools'))
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$version = '0.9.3'
$sha256 = '9e2942533ef1c592c4a70bdb384cae1550a3f5fc9ae40379b6662e3d2f16fe02'
$destination = Join-Path $CacheRoot "cargo-about-$version"
if (Test-Path -LiteralPath $destination) { throw "Tool cache already exists; refusing to overwrite: $destination" }
New-Item -ItemType Directory -Path $CacheRoot -Force | Out-Null
# Download and extraction each get a new, empty directory; never run scripts from either.
$download = Join-Path $CacheRoot ([guid]::NewGuid().ToString('N') + '-download')
$extract = Join-Path $CacheRoot ([guid]::NewGuid().ToString('N') + '-extract')
New-Item -ItemType Directory -Path $download, $extract | Out-Null
try {
    $archive = Join-Path $download 'cargo-about.tar.gz'
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/EmbarkStudios/cargo-about/releases/download/$version/cargo-about-$version-x86_64-pc-windows-msvc.tar.gz" -OutFile $archive
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant() -cne $sha256) { throw 'cargo-about archive SHA256 mismatch.' }
    & (Join-Path $env:SystemRoot 'System32\tar.exe') -xzf $archive -C $extract
    if ($LASTEXITCODE -ne 0) { throw 'cargo-about extraction failed.' }
    $binaries = @(Get-ChildItem -LiteralPath $extract -Recurse -File -Filter cargo-about.exe)
    if ($binaries.Count -ne 1) { throw 'Expected exactly one cargo-about.exe.' }
    New-Item -ItemType Directory -Path $destination -ErrorAction Stop | Out-Null
    Copy-Item -LiteralPath $binaries[0].FullName -Destination (Join-Path $destination 'cargo-about.exe')
    Write-Output (Join-Path $destination 'cargo-about.exe')
} finally {
    Remove-Item -LiteralPath $download, $extract -Recurse -Force
}
