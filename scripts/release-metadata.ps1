[CmdletBinding()]
param(
    [string]$Tag,
    [switch]$RequireRepository,
    [string]$ExpectedRepository = $env:GITHUB_REPOSITORY,
    [string]$GitHubOutput
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$manifest = Get-Content -LiteralPath (Join-Path $root 'Cargo.toml') -Raw -Encoding UTF8
# Deliberately accept only literal, single-line values. Unsupported TOML syntax fails closed.
function Get-LiteralValue([string]$Table, [string]$Key) {
    $sections = [regex]::Matches($manifest, '(?ms)^\[' + [regex]::Escape($Table) + '\]\s*\r?\n(?<body>.*?)(?=^\[|\z)')
    if ($sections.Count -ne 1) { throw "Expected one [$Table] table in Cargo.toml." }
    $values = [regex]::Matches($sections[0].Groups['body'].Value, '(?m)^' + [regex]::Escape($Key) + '\s*=\s*"(?<value>[^"\\\r\n]*)"\s*(?:#[^\r\n]*)?\r?$')
    if ($values.Count -ne 1) { throw "Expected one literal $Key in [$Table]." }
    return $values[0].Groups['value'].Value
}
$name = Get-LiteralValue 'package' 'name'
if ($name -cne 'winmoos') { throw 'The release package must be named winmoos.' }
$version = Get-LiteralValue 'package' 'version'
$number = '(?:0|[1-9][0-9]*)'
$identifier = '(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
if ($version -cnotmatch "^$number\.$number\.$number(?:-$identifier(?:\.$identifier)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$") { throw 'Invalid package SemVer.' }
$lock = Get-Content -LiteralPath (Join-Path $root 'Cargo.lock') -Raw -Encoding UTF8
$lockVersions = @()
foreach ($entry in [regex]::Matches($lock, '(?ms)^\[\[package\]\]\s*\r?\n(?<body>.*?)(?=^\[\[package\]\]|\z)')) {
    $body = $entry.Groups['body'].Value
    $entryName = [regex]::Match($body, '(?m)^name\s*=\s*"(?<value>[^"\\\r\n]*)"\s*\r?$')
    if ($entryName.Success -and $entryName.Groups['value'].Value -ceq $name) {
        $entryVersion = [regex]::Match($body, '(?m)^version\s*=\s*"(?<value>[^"\\\r\n]*)"\s*\r?$')
        if (-not $entryVersion.Success) { throw 'Cargo.lock winmoos entry is missing a literal version.' }
        $lockVersions += $entryVersion.Groups['value'].Value
    }
}
if ($lockVersions.Count -ne 1) { throw 'Cargo.lock must contain exactly one winmoos package entry.' }
if ($lockVersions[0] -cne $version) { throw 'Cargo.lock winmoos version must equal Cargo.toml package.version.' }
$repository = Get-LiteralValue 'package.metadata.winmoos' 'github-repository'
if ($repository) {
    $parts = $repository.Split('/')
    if ($parts.Count -ne 2 -or $parts[0].Length -gt 39 -or $parts[0] -cnotmatch '^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$' -or $parts[1].Length -gt 100 -or $parts[1] -in @('.', '..') -or $parts[1] -cnotmatch '^[A-Za-z0-9_.-]+$') { throw 'github-repository must be empty or a valid GitHub owner/repository.' }
}
if ($RequireRepository) {
    if (-not $repository -or -not $ExpectedRepository -or $repository -cne $ExpectedRepository) { throw 'Release requires a non-empty github-repository exactly matching GITHUB_REPOSITORY.' }
    if (-not $Tag) { throw 'Release requires an explicit tag.' }
}
if ($Tag -and $Tag -cne "v$version") { throw "Tag must exactly equal v$version." }
$changelog = Get-Content -LiteralPath (Join-Path $root 'CHANGELOG.md') -Raw -Encoding UTF8
$headings = [regex]::Matches($changelog, '(?m)^##\s+(?:\[' + [regex]::Escape($version) + '\]|' + [regex]::Escape($version) + ')(?:\s+-\s+[^\r\n]+)?\s*\r?$')
if ($headings.Count -ne 1) { throw "CHANGELOG.md must contain exactly one ## [$version] section." }
$start = $headings[0].Index + $headings[0].Length
$tail = $changelog.Substring($start)
$next = [regex]::Match($tail, '(?m)^##\s+')
$notes = if ($next.Success) { $tail.Substring(0, $next.Index).Trim() } else { $tail.Trim() }
if ([string]::IsNullOrWhiteSpace($notes)) { throw 'Version changelog section must not be empty.' }
$prerelease = ($version.Split('+')[0] -match '-')
if ($GitHubOutput) {
    $lines = @("version=$version", "tag=v$version", "repository=$repository", "prerelease=$($prerelease.ToString().ToLowerInvariant())", "notes_base64=$([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($notes)))")
    [IO.File]::AppendAllText($GitHubOutput, (($lines -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
}
[pscustomobject]@{ Version = $version; Tag = "v$version"; Repository = $repository; Prerelease = $prerelease; Notes = $notes }
