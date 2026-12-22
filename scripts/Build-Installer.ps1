#requires -Version 5.1
<#
.SYNOPSIS
  Build the Rust Ditto release binary and NSIS Windows installer.
.DESCRIPTION
  Builds the `ditto` release binary (unless -SkipBuild is passed), stages the
  executable and license into target/installer-stage, and invokes makensis to
  produce target/Ditto-<version>-setup.exe.
.PARAMETER SkipBuild
  Reuse the existing target/release/ditto.exe instead of running cargo build.
.PARAMETER OutFile
  Installer output path. Defaults to target/Ditto-<version>-setup.exe.
.PARAMETER Suffix
  Optional suffix appended to the install identity (install folder, shortcut,
  uninstall entry) for non-colliding install tests (e.g. -Suffix " Test").
#>
param(
  [switch]$SkipBuild,
  [string]$OutFile,
  [string]$Suffix = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$app = Join-Path $root "app"
$release = Join-Path $root "target\release"
$stage = Join-Path $root "target\installer-stage"

$makensisCmd = Get-Command makensis -ErrorAction SilentlyContinue
$makensis = if ($makensisCmd) { $makensisCmd.Source } else { $null }
if (-not $makensis) {
  $candidates = @(
    (Join-Path ${env:ProgramFiles(x86)} "NSIS\makensis.exe"),
    (Join-Path $env:ProgramFiles "NSIS\makensis.exe")
  )
  $makensis = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}
if (-not $makensis) {
  throw "makensis not found. Install NSIS (e.g. choco install nsis -y)."
}

if (-not $SkipBuild) {
  Push-Location $root
  try {
    cargo build --release --locked -p ditto
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit $LASTEXITCODE)" }
  } finally {
    Pop-Location
  }
}

$exe = Join-Path $release "ditto.exe"
if (-not (Test-Path $exe)) { throw "Release executable not found: $exe" }

# The installer does not include the Visual C++ runtime, so ditto.exe must not import it.
$binary = [IO.File]::ReadAllText($exe, [Text.Encoding]::GetEncoding(28591))
if ($binary -match '(VCRUNTIME|MSVCP)140\w*\.dll') {
  throw "ditto.exe needs $($Matches[0]). Check crt-static in .cargo/config.toml."
}

$versionMatch = Select-String -Path (Join-Path $app "Cargo.toml") -Pattern '^version = "(.+)"' | Select-Object -First 1
if (-not $versionMatch) { throw "Could not determine version from app/Cargo.toml" }
$version = $versionMatch.Matches.Groups[1].Value

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage | Out-Null
Copy-Item $exe $stage

$license = Join-Path $root "LICENSE"
if (Test-Path $license) {
  Copy-Item $license $stage
}

if (-not $OutFile) {
  $OutFile = Join-Path $root "target\Ditto-$version-setup.exe"
}
$outDir = Split-Path $OutFile -Parent
if ($outDir -and -not (Test-Path $outDir)) {
  New-Item -ItemType Directory -Path $outDir | Out-Null
}

& $makensis /INPUTCHARSET UTF8 "/DVERSION=$version" "/DSTAGE=$stage" "/DOUTFILE=$OutFile" "/DNAME_SUFFIX=$Suffix" (Join-Path $app "installer\ditto.nsi")
if ($LASTEXITCODE -ne 0) { throw "makensis failed (exit $LASTEXITCODE)" }
Write-Output "Installer: $OutFile"
