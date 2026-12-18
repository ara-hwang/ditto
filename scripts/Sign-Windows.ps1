#requires -Version 5.1
<#
.SYNOPSIS
  Sign Windows files with an Authenticode certificate, or skip when none is set.
.DESCRIPTION
  Reads a base64-encoded PFX from $env:WINDOWS_CERTIFICATE_PFX_BASE64 and its
  password from $env:WINDOWS_CERTIFICATE_PASSWORD. When the certificate is not
  set, prints a notice and exits 0, so unsigned builds keep working. The PFX
  is written to a temporary file that is deleted afterwards.
.PARAMETER Path
  Files to sign.
.PARAMETER TimestampUrl
  RFC 3161 timestamp server. Defaults to $env:WINDOWS_TIMESTAMP_URL, then
  http://timestamp.digicert.com.
#>
param(
  [Parameter(Mandatory = $true)][string[]]$Path,
  [string]$TimestampUrl = $env:WINDOWS_TIMESTAMP_URL
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($env:WINDOWS_CERTIFICATE_PFX_BASE64)) {
  Write-Host "No signing certificate is set; leaving $($Path -join ', ') unsigned."
  exit 0
}
if ([string]::IsNullOrWhiteSpace($TimestampUrl)) {
  $TimestampUrl = "http://timestamp.digicert.com"
}

$kits = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
$signtool = Get-ChildItem -Path $kits -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
  Where-Object { $_.FullName -match '\\x64\\' } |
  Sort-Object FullName -Descending |
  Select-Object -First 1
if (-not $signtool) { throw "signtool.exe not found under $kits" }

$pfx = Join-Path ([System.IO.Path]::GetTempPath()) ("ditto-signing-" + [guid]::NewGuid() + ".pfx")
try {
  [System.IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE_PFX_BASE64))
  foreach ($file in $Path) {
    if (-not (Test-Path $file)) { throw "File to sign not found: $file" }
    & $signtool.FullName sign /fd SHA256 /td SHA256 /tr $TimestampUrl /f $pfx /p $env:WINDOWS_CERTIFICATE_PASSWORD /d "Ditto" $file
    if ($LASTEXITCODE -ne 0) { throw "signtool sign failed for $file (exit $LASTEXITCODE)" }
    & $signtool.FullName verify /pa $file
    if ($LASTEXITCODE -ne 0) { throw "signtool verify failed for $file (exit $LASTEXITCODE)" }
  }
} finally {
  if (Test-Path $pfx) { Remove-Item $pfx -Force }
}
