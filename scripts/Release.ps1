#requires -Version 5.1
<#
.SYNOPSIS
  Release Ditto Rust from master with a version made from today's date.
.DESCRIPTION
  Sets the version in app/Cargo.toml and Cargo.lock, commits, tags, and pushes
  master and the tag together. The tag starts .github/workflows/rust-release.yml,
  which publishes the release. See docs/releasing.md.
.PARAMETER DryRun
  Only show the version that would be released.
.PARAMETER Yes
  Do not ask before pushing.
#>
param(
  [switch]$DryRun,
  [switch]$Yes
)

$ErrorActionPreference = "Stop"

# YY.MMDD.R for $Now's date in Korea (UTC+9, no daylight saving), wherever this runs.
# Cargo rejects leading zeros, so January 5 is 105, not 0105. R is one more than the
# highest R among $Tags for that date, so a second release on one day gets .2.
function Get-NextVersion([DateTimeOffset]$Now, [string[]]$Tags = @()) {
  $date = $Now.ToOffset([TimeSpan]::FromHours(9))
  $day = "{0}.{1}" -f ($date.Year % 100), ($date.Month * 100 + $date.Day)
  $release = 0
  foreach ($tag in $Tags) {
    if ($tag -match "^v$([regex]::Escape($day))\.(\d+)$") {
      $release = [Math]::Max($release, [int]$Matches[1])
    }
  }
  "$day.$($release + 1)"
}

# Replaces the ditto version in the text of app/Cargo.toml or Cargo.lock.
function Set-DittoVersion([string]$Text, [string]$Version) {
  $pattern = [regex]'(name = "ditto"\r?\nversion = ")[^"]+(")'
  if ($pattern.Matches($Text).Count -ne 1) { throw "Expected one ditto version to replace" }
  $pattern.Replace($Text, "`${1}$Version`${2}")
}

function Invoke-Git {
  $output = & git -C $root @args
  if ($LASTEXITCODE -ne 0) { throw "git $args failed (exit $LASTEXITCODE)" }
  $output
}

# Dot-sourcing loads only the functions (scripts/Release.Tests.ps1).
if ($MyInvocation.InvocationName -eq ".") { return }

$root = Split-Path $PSScriptRoot -Parent
$files = @("app/Cargo.toml", "Cargo.lock")

if ((Invoke-Git rev-parse --abbrev-ref HEAD) -ne "master") { throw "Release from master." }
if (Invoke-Git status --porcelain --untracked-files=no) { throw "Commit or discard local changes first." }
Invoke-Git fetch --quiet --tags origin master
if ((Invoke-Git rev-parse HEAD) -ne (Invoke-Git rev-parse origin/master)) {
  throw "master and origin/master differ. Pull or push first."
}

$tags = @(Invoke-Git tag --list "v*")
$version = Get-NextVersion ([DateTimeOffset]::UtcNow) $tags
$tag = "v$version"

# Installed copies are only offered a higher version, so a wrong PC clock must not release.
$latest = $tags | Where-Object { $_ -match '^v\d+\.\d+\.\d+$' } |
  ForEach-Object { [version]$_.Substring(1) } | Sort-Object | Select-Object -Last 1
if ($latest -and [version]$version -le $latest) {
  throw "$version is not higher than the last release $latest. Check this PC's date."
}

Write-Host "Next release: $tag (last: $(if ($latest) { "v$latest" } else { 'none' }))"
if ($DryRun) { return }
if (-not $Yes -and (Read-Host "Pushing $tag publishes a public release. Continue? (y/N)") -ne "y") {
  Write-Host "Cancelled."
  return
}

foreach ($file in $files) {
  $path = Join-Path $root $file
  [IO.File]::WriteAllText($path, (Set-DittoVersion ([IO.File]::ReadAllText($path)) $version))
}
cargo metadata --locked --no-deps --format-version 1 --manifest-path (Join-Path $root "Cargo.toml") | Out-Null
if ($LASTEXITCODE -ne 0) {
  Invoke-Git checkout @files
  throw "Cargo rejected version $version. The version files were restored."
}

# The files already hold this version when its tag was deleted to release again.
if (Invoke-Git status --porcelain --untracked-files=no) {
  Invoke-Git commit --quiet -m "Set ditto app version to $version for $tag release" @files
}
Invoke-Git tag -a $tag -m $tag
Invoke-Git push --atomic origin master $tag
Write-Host "Pushed $tag. Progress: https://github.com/ara-hwang/ditto/actions/workflows/rust-release.yml"
