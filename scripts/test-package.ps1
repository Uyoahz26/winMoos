# Cargo-free contract tests. Synthetic PE bytes are test fixtures, never release executables.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$meta = & (Join-Path $PSScriptRoot 'release-metadata.ps1')
$temp = Join-Path ([IO.Path]::GetTempPath()) ('winmoos-package-tests-' + [guid]::NewGuid().ToString('N'))
$stage = Join-Path $temp 'stage'
$output = Join-Path $temp 'output'
$versionDir = Join-Path $output $meta.Version
$zipName = "winMoos-$($meta.Version)-windows-x64.zip"
$zipPath = Join-Path $versionDir $zipName
$sumsPath = Join-Path $versionDir 'SHA256SUMS.txt'
$package = Join-Path $PSScriptRoot 'package.ps1'
New-Item -ItemType Directory -Path $stage, $versionDir | Out-Null
Add-Type -AssemblyName System.IO.Compression.FileSystem
$script:passed = 0
function Assert-Throws([scriptblock]$Action, [string]$Pattern) {
    $caught = $null
    try { & $Action } catch { $caught = $_ }
    if (-not $caught -or $caught.Exception.Message -notlike $Pattern) { throw "Expected failure '$Pattern', got '$caught'." }
    $script:passed++
}
function Save-TestZip {
    if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath }
    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $zipPath)
    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText($sumsPath, "$hash  $zipName`n", (New-Object Text.UTF8Encoding($false)))
}
try {
    foreach ($doc in @('README.md', 'README.en.md', 'CHANGELOG.md', 'LICENSE')) { Copy-Item -LiteralPath (Join-Path $root $doc) -Destination (Join-Path $stage $doc) }
    $pe = New-Object byte[] 128
    $pe[0] = 0x4d; $pe[1] = 0x5a; $pe[0x3c] = 0x40
    $pe[0x40] = 0x50; $pe[0x41] = 0x45; $pe[0x44] = 0x64; $pe[0x45] = 0x86
    [IO.File]::WriteAllBytes((Join-Path $stage 'winMoos.exe'), $pe)
    [IO.File]::WriteAllText((Join-Path $stage 'THIRD-PARTY-LICENSES.html'), 'cargo-about 0.9.3 Hack-Regular.txt OFL.txt UFL.txt emoji-icon-font-mit-license.txt')
    Save-TestZip
    & $package -OutputRoot $output -VerifyOnly
    $script:passed++
    Assert-Throws { & $package -OutputRoot $output } 'Version output already exists*'
    [IO.File]::AppendAllText($sumsPath, 'tampered')
    Assert-Throws { & $package -OutputRoot $output -VerifyOnly } 'SHA256SUMS.txt does not match*'
    Save-TestZip
    [IO.File]::WriteAllText((Join-Path $stage 'unexpected.txt'), 'extra')
    Save-TestZip
    Assert-Throws { & $package -OutputRoot $output -VerifyOnly } 'ZIP must have exactly*'
    Remove-Item -LiteralPath (Join-Path $stage 'unexpected.txt')
    $pe[0x44] = 0x4c; $pe[0x45] = 0x01
    [IO.File]::WriteAllBytes((Join-Path $stage 'winMoos.exe'), $pe)
    Save-TestZip
    Assert-Throws { & $package -OutputRoot $output -VerifyOnly } 'Executable is not a Windows x64 PE*'
    $pe[0x44] = 0x64; $pe[0x45] = 0x86
    [IO.File]::WriteAllBytes((Join-Path $stage 'winMoos.exe'), $pe)
    [IO.File]::AppendAllText((Join-Path $stage 'README.md'), 'tampered')
    Save-TestZip
    Assert-Throws { & $package -OutputRoot $output -VerifyOnly } 'Packaged README.md differs*'
    Copy-Item -LiteralPath (Join-Path $root 'README.md') -Destination (Join-Path $stage 'README.md') -Force
    [IO.File]::WriteAllText((Join-Path $stage 'THIRD-PARTY-LICENSES.html'), 'cargo-about 0.9.3')
    Save-TestZip
    Assert-Throws { & $package -OutputRoot $output -VerifyOnly } 'Missing license notice*'
    Assert-Throws { & (Join-Path $PSScriptRoot 'release-metadata.ps1') -Tag 'v999.0.0' } 'Tag must exactly equal*'
    # Copy only the metadata script into a disposable fixture repository to test TOML contracts.
    $fixture = Join-Path $temp 'metadata-fixture'
    $fixtureScripts = Join-Path $fixture 'scripts'
    New-Item -ItemType Directory -Path $fixtureScripts | Out-Null
    $fixtureScript = Join-Path $fixtureScripts 'release-metadata.ps1'
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'release-metadata.ps1') -Destination $fixtureScript
    $manifest = "[package]`nname = `"winmoos`"`nversion = `"1.2.3-rc.1`"`n[package.metadata.winmoos]`ngithub-repository = `"a/repo`"`n"
    $lock = "version = 3`n`n[[package]]`nname = `"winmoos`"`nversion = `"1.2.3-rc.1`"`n"
    [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.toml'), $manifest)
    [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.lock'), $lock)
    [IO.File]::WriteAllText((Join-Path $fixture 'CHANGELOG.md'), "## [1.2.3-rc.1] - 2026-12-17`n`nTest prerelease.`n")
    $fixtureMeta = & $fixtureScript -Tag 'v1.2.3-rc.1' -RequireRepository -ExpectedRepository 'a/repo'
    if (-not $fixtureMeta.Prerelease) { throw 'Prerelease flag missing.' }
    $script:passed++
    [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.lock'), $lock.Replace('1.2.3-rc.1', '1.2.3-rc.2'))
    Assert-Throws { & $fixtureScript } 'Cargo.lock winmoos version must equal*'
    [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.lock'), "version = 3`n")
    Assert-Throws { & $fixtureScript } 'Cargo.lock must contain exactly one*'
    [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.lock'), $lock)
    Assert-Throws { & $fixtureScript -Tag 'v1.2.3-rc.1' -RequireRepository -ExpectedRepository 'another/repo' } 'Release requires a non-empty*'
    foreach ($invalidRepo in @('a-/repo', 'a/.', 'a/..', '-a/repo', 'a/b/c')) {
        [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.toml'), $manifest.Replace('a/repo', $invalidRepo))
        Assert-Throws { & $fixtureScript } 'github-repository must be empty or a valid*'
    }
    [IO.File]::WriteAllText((Join-Path $fixture 'Cargo.toml'), $manifest.Replace('a/repo', ''))
    Assert-Throws { & $fixtureScript -Tag 'v1.2.3-rc.1' -RequireRepository -ExpectedRepository 'a/repo' } 'Release requires a non-empty*'
    Write-Host "Package/metadata contract tests passed: $script:passed (no Cargo, GUI or network)."
} finally { Remove-Item -LiteralPath $temp -Recurse -Force }
