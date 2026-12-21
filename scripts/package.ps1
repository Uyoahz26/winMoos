[CmdletBinding()]
param(
    [string]$OutputRoot,
    [string]$CargoAboutPath = (Join-Path $env:LOCALAPPDATA 'winMoos\release-tools\cargo-about-0.9.3\cargo-about.exe'),
    [switch]$AllowNetwork,
    [switch]$VerifyOnly,
    [string]$Tag,
    [switch]$RequireRepository
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$metadata = & (Join-Path $PSScriptRoot 'release-metadata.ps1') -Tag $Tag -RequireRepository:$RequireRepository
if (-not $OutputRoot) { $OutputRoot = Join-Path $root 'artifacts' }
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
# Never package into the existing delivery/build/install locations.
foreach ($protected in @($root, (Join-Path $root 'dist'), (Join-Path $root 'target'), (Join-Path $root 'src'), $PSScriptRoot, (Join-Path $root '.git'))) {
    if ($OutputRoot -ieq $protected -or ($protected -ine $root -and $OutputRoot.StartsWith($protected + '\', [StringComparison]::OrdinalIgnoreCase))) { throw "Use an isolated output root, not $OutputRoot." }
}
$destination = Join-Path $OutputRoot $metadata.Version
$zipName = "winMoos-$($metadata.Version)-windows-x64.zip"
$zipPath = Join-Path $destination $zipName
$sumsPath = Join-Path $destination 'SHA256SUMS.txt'
$expectedEntries = @('winMoos.exe', 'README.md', 'README.en.md', 'CHANGELOG.md', 'LICENSE', 'THIRD-PARTY-LICENSES.html')
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Assert-X64PE([IO.Stream]$Stream) {
    $reader = New-Object IO.BinaryReader($Stream, [Text.Encoding]::UTF8, $true)
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'Missing executable MZ header.' }
        $Stream.Position = 0x3c
        $offset = $reader.ReadUInt32()
        if ($offset -gt ($Stream.Length - 6)) { throw 'Invalid executable PE header offset.' }
        $Stream.Position = $offset
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) { throw 'Executable is not a Windows x64 PE.' }
    } finally { $reader.Dispose() }
}
function Get-InputFingerprint {
    $inputs = @('Cargo.toml', 'Cargo.lock', 'build.rs', 'rust-toolchain.toml', 'about.toml', 'about.hbs', 'README.md', 'README.en.md', 'CHANGELOG.md', 'LICENSE', '.cargo\config.toml', 'scripts\build.ps1', 'scripts\package.ps1', 'scripts\release-metadata.ps1') | ForEach-Object { Join-Path $root $_ }
    $inputs += @(Get-ChildItem -LiteralPath (Join-Path $root 'src'), (Join-Path $root 'assets') -Recurse -File | Where-Object { $_.FullName -notmatch '[\\/]screenshots[\\/]' } | ForEach-Object { $_.FullName })
    return (($inputs | Sort-Object | ForEach-Object { (Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash }) -join ':')
}
function Assert-Package {
    if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf) -or -not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) { throw 'Package ZIP or SHA256SUMS.txt is missing.' }
    $sums = [IO.File]::ReadAllText($sumsPath)
    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($sums -cne "$hash  $zipName`n") { throw 'SHA256SUMS.txt does not match the package ZIP.' }
    $zip = [IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        $names = @($zip.Entries | ForEach-Object { $_.FullName })
        if ($names.Count -ne $expectedEntries.Count -or @(Compare-Object -CaseSensitive $expectedEntries $names).Count -ne 0 -or @($names | Select-Object -Unique).Count -ne $names.Count) { throw 'ZIP must have exactly the six expected root files.' }
        foreach ($entry in $zip.Entries) {
            if ($entry.Length -lt 1 -or $entry.Length -gt 100MB) { throw "Invalid entry size: $($entry.FullName)" }
            $stream = $entry.Open()
            $buffer = New-Object IO.MemoryStream
            try {
                $stream.CopyTo($buffer)
                $buffer.Position = 0
                if ($entry.FullName -ceq 'winMoos.exe') { Assert-X64PE $buffer }
                elseif ($entry.FullName -ceq 'THIRD-PARTY-LICENSES.html') {
                    $html = [Text.Encoding]::UTF8.GetString($buffer.ToArray())
                    foreach ($notice in @('cargo-about 0.9.3', 'Hack-Regular.txt', 'OFL.txt', 'UFL.txt', 'emoji-icon-font-mit-license.txt')) {
                        if (-not $html.Contains($notice)) { throw "Missing license notice: $notice" }
                    }
                } else {
                    $original = [IO.File]::ReadAllBytes((Join-Path $root $entry.FullName))
                    $sha = [Security.Cryptography.SHA256]::Create()
                    try {
                        if ([Convert]::ToBase64String($sha.ComputeHash($original)) -cne [Convert]::ToBase64String($sha.ComputeHash($buffer.ToArray()))) { throw "Packaged $($entry.FullName) differs from the source file." }
                    } finally { $sha.Dispose() }
                }
            } finally { $stream.Dispose(); $buffer.Dispose() }
        }
    } finally { $zip.Dispose() }
    Write-Host "Verified $zipPath ($hash)"
}
if ($VerifyOnly) { Assert-Package; return }
if (Test-Path -LiteralPath $destination) { throw "Version output already exists; refusing to overwrite any artifact: $destination" }
if (-not (Test-Path -LiteralPath $CargoAboutPath -PathType Leaf)) { throw 'Install cargo-about first with scripts/install-release-tools.ps1 (network required only for installation).' }
$toolVersion = & $CargoAboutPath --version
if ($LASTEXITCODE -ne 0 -or "$toolVersion".Trim() -cne 'cargo-about 0.9.3') { throw 'Exactly cargo-about 0.9.3 is required.' }
New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
# New-Item (without -Force) reserves this version; failed attempts remain for inspection.
New-Item -ItemType Directory -Path $destination -ErrorAction Stop | Out-Null
$work = Join-Path $destination '_work'
$stage = Join-Path $work 'package'
$buildTarget = Join-Path $work 'target'
New-Item -ItemType Directory -Path $stage, $buildTarget | Out-Null
$oldEnvironment = @{}
foreach ($key in @('CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET', 'CARGO_NET_OFFLINE', 'CARGO_HOME', 'RUSTUP_HOME', 'RUSTUP_TOOLCHAIN', 'RUSTUP_AUTO_INSTALL', 'PATH')) { $oldEnvironment[$key] = [Environment]::GetEnvironmentVariable($key, 'Process') }
try {
    if (-not $env:CARGO_HOME -and (Test-Path 'D:\Development\Rust\cargo')) {
        $env:CARGO_HOME = 'D:\Development\Rust\cargo'
        if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = 'D:\Development\Rust\rustup' }
    }
    if ($env:CARGO_HOME) { $env:PATH = (Join-Path $env:CARGO_HOME 'bin') + ';' + $env:PATH }
    $env:CARGO_TARGET_DIR = $buildTarget
    $env:CARGO_BUILD_TARGET = 'x86_64-pc-windows-msvc'
    $env:CARGO_NET_OFFLINE = if ($AllowNetwork) { 'false' } else { 'true' }
    $env:RUSTUP_TOOLCHAIN = '1.100.1-x86_64-pc-windows-msvc'
    if (-not $AllowNetwork) { $env:RUSTUP_AUTO_INSTALL = '0' }
    # rustup shims may download even when Cargo is offline. Check without invoking a shim.
    $installed = & rustup.exe toolchain list
    if ($LASTEXITCODE -ne 0) { throw 'Could not list installed Rust toolchains.' }
    if (($installed -join "`n") -notmatch '(?m)^1\.100\.1-x86_64-pc-windows-msvc(?:\s|$)') {
        if (-not $AllowNetwork) { throw 'Offline packaging requires Rust 1.100.1 already installed with rustfmt, clippy and the Windows x64 target. Run rustup toolchain install 1.100.1 --profile minimal --component rustfmt --component clippy --target x86_64-pc-windows-msvc while online.' }
        & rustup.exe toolchain install 1.100.1 --profile minimal --component rustfmt --component clippy --target x86_64-pc-windows-msvc
        if ($LASTEXITCODE -ne 0) { throw 'Installing pinned Rust failed.' }
    }
    $inputFingerprint = Get-InputFingerprint
    # No old target/dist executable is accepted, and no verification-skipping option is provided.
    & (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'build.ps1') -Action verify
    if ($LASTEXITCODE -ne 0) { throw 'Release verification/build failed.' }
    $exe = Join-Path $buildTarget 'x86_64-pc-windows-msvc\release\winmoos.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Fresh release executable was not produced in the isolated target.' }
    $fileVersion = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
    if ($fileVersion.ProductVersion -cne $metadata.Version) { throw 'Executable ProductVersion does not match Cargo.toml.' }
    $args = @('generate', '--manifest-path', (Join-Path $root 'Cargo.toml'), '--config', (Join-Path $root 'about.toml'), '--target', 'x86_64-pc-windows-msvc', '--locked', '--fail')
    if (-not $AllowNetwork) { $args += '--offline' }
    $licenseJson = Join-Path $work 'licenses.json'
    & $CargoAboutPath @args --format json --output-file $licenseJson
    if ($LASTEXITCODE -ne 0) { throw 'Dependency license resolution failed.' }
    $licenses = Get-Content -LiteralPath $licenseJson -Raw -Encoding UTF8 | ConvertFrom-Json
    if (@($licenses.crates).Count -lt 2 -or @($licenses.licenses).Count -lt 1) { throw 'Dependency license report is empty.' }
    # Some published crates omit LICENSE. Their full upstream texts are vendored in
    # about.hbs at checked publication commits; no license-network cache is needed.
    $reviewed = @{}
    $template = [IO.File]::ReadAllText((Join-Path $root 'about.hbs'))
    $blocks = [regex]::Matches($template, '(?s)<section class="reviewed-source" data-license-id="(?<id>[^"]+)" data-crates="(?<crates>[^"]+)" data-sha256="(?<hash>[a-f0-9]{64})" data-source-url="https://raw\.githubusercontent\.com/[^/]+/[^/]+/[a-f0-9]{40}/[^"]+">.*?<pre>(?<text>.*?)</pre></section>')
    foreach ($block in $blocks) {
        $text = [Net.WebUtility]::HtmlDecode($block.Groups['text'].Value)
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $hash = ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)))).Replace('-', '').ToLowerInvariant() } finally { $sha.Dispose() }
        if ($hash -cne $block.Groups['hash'].Value) { throw 'Reviewed upstream license text SHA256 mismatch in about.hbs.' }
        foreach ($crateKey in $block.Groups['crates'].Value.Split(' ')) { $reviewed["$crateKey|$($block.Groups['id'].Value)"] = $true }
    }
    foreach ($license in $licenses.licenses) {
        # --fail alone does NOT reject canonical-text fallback. Only exact reviewed
        # package@version + SPDX pairs with a verified full upstream notice may pass.
        if ([string]::IsNullOrWhiteSpace($license.text)) { throw "Missing license text for $($license.id)." }
        if (-not $license.source_path) {
            foreach ($used in $license.used_by) {
                $key = "$($used.crate.name)@$($used.crate.version)|$($license.id)"
                if (-not $reviewed.ContainsKey($key)) { throw "Unverified canonical license fallback: $key. Review and vendor the complete upstream notice or add a checksummed local clarification in about.toml." }
            }
        }
    }
    foreach ($crate in $licenses.crates) {
        $id = $crate.package.id
        if ($crate.license -in @('Unknown', 'Ignore') -or -not @($licenses.licenses | Where-Object { @($_.used_by | Where-Object { $_.crate.id -ceq $id }).Count -gt 0 }).Count) { throw "Missing license coverage: $($crate.package.name) $($crate.package.version)" }
    }
    $htmlPath = Join-Path $stage 'THIRD-PARTY-LICENSES.html'
    & $CargoAboutPath @args (Join-Path $root 'about.hbs') --output-file $htmlPath
    if ($LASTEXITCODE -ne 0) { throw 'License HTML generation failed.' }
    $fonts = @($licenses.crates | Where-Object { $_.package.name -ceq 'epaint_default_fonts' })
    if ($fonts.Count -ne 1 -or $fonts[0].package.version -cne '0.31.1') { throw 'Embedded font package changed; review its complete font/license inventory before packaging.' }
    $fontRoot = Join-Path (Split-Path -Parent $fonts[0].package.manifest_path) 'fonts'
    $knownFonts = @('Hack-Regular.ttf', 'NotoEmoji-Regular.ttf', 'Ubuntu-Light.ttf', 'emoji-icon-font.ttf')
    if (@(Compare-Object -CaseSensitive $knownFonts @(Get-ChildItem -LiteralPath $fontRoot -File -Filter '*.ttf' | ForEach-Object { $_.Name })).Count -ne 0) { throw 'Embedded font inventory changed; review licenses.' }
    $fontHtml = '<section><h2>Embedded font copyright and license notices</h2>'
    foreach ($notice in @('Hack-Regular.txt', 'OFL.txt', 'UFL.txt', 'emoji-icon-font-mit-license.txt')) {
        $text = [IO.File]::ReadAllText((Join-Path $fontRoot $notice))
        if ([string]::IsNullOrWhiteSpace($text)) { throw "Empty font license: $notice" }
        $fontHtml += '<h3>' + $notice + '</h3><pre>' + [Net.WebUtility]::HtmlEncode($text) + '</pre>'
    }
    $fontHtml += '</section>'
    $html = [IO.File]::ReadAllText($htmlPath)
    $marker = '<!-- WINMOOS_EMBEDDED_FONT_NOTICES -->'
    if (-not $html.Contains($marker)) { throw 'Font license insertion marker missing.' }
    [IO.File]::WriteAllText($htmlPath, $html.Replace($marker, $fontHtml), (New-Object Text.UTF8Encoding($false)))
    if ((Get-InputFingerprint) -cne $inputFingerprint) { throw 'Release inputs changed during verification; refusing to package a mixed/stale build. Use a fresh isolated output root after reviewing changes.' }
    Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'winMoos.exe')
    foreach ($doc in @('README.md', 'README.en.md', 'CHANGELOG.md', 'LICENSE')) { Copy-Item -LiteralPath (Join-Path $root $doc) -Destination (Join-Path $stage $doc) }
    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $zipPath, [IO.Compression.CompressionLevel]::Optimal, $false)
    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText($sumsPath, "$hash  $zipName`n", (New-Object Text.UTF8Encoding($false)))
    Assert-Package
    Remove-Item -LiteralPath $work -Recurse -Force
    Write-Host "Portable package complete: $destination"
} finally {
    foreach ($key in $oldEnvironment.Keys) { [Environment]::SetEnvironmentVariable($key, $oldEnvironment[$key], 'Process') }
}
