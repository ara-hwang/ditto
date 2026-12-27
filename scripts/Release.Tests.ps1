BeforeAll {
  . $PSScriptRoot/Release.ps1
  function At([string]$Time) { [DateTimeOffset]::Parse($Time, [cultureinfo]::InvariantCulture) }
}

Describe "Get-NextVersion" {
  It "uses the date and ignores the old numbers" {
    Get-NextVersion (At "2026-12-27T13:00:00+09:00") @("v0.0.1", "v0.0.2") | Should -Be "26.1227.1"
    Get-NextVersion (At "2026-12-27T13:00:00+09:00") | Should -Be "26.1227.1"
  }

  It "writes January to September without a leading zero" {
    Get-NextVersion (At "2027-01-05T09:00:00+09:00") | Should -Be "27.105.1"
    Get-NextVersion (At "2027-09-30T09:00:00+09:00") | Should -Be "27.930.1"
    Get-NextVersion (At "2027-10-01T09:00:00+09:00") | Should -Be "27.1001.1"
  }

  It "counts up from the highest release of the same day" {
    $now = At "2026-12-27T20:00:00+09:00"
    Get-NextVersion $now @("v26.1227.1") | Should -Be "26.1227.2"
    Get-NextVersion $now @("v26.1227.9", "v26.1227.10", "v26.1226.12") | Should -Be "26.1227.11"
    Get-NextVersion $now @("v26.1227.3-beta", "v25.1227.4", "v126.1227.5") | Should -Be "26.1227.1"
  }

  It "changes the date at midnight in Korea" {
    Get-NextVersion (At "2026-12-31T14:59:59Z") | Should -Be "26.1231.1"
    Get-NextVersion (At "2026-12-31T15:00:00Z") | Should -Be "27.101.1"
  }
}

Describe "Set-DittoVersion" {
  It "changes only the ditto version in the real <_>" -ForEach "app/Cargo.toml", "Cargo.lock" {
    $text = [IO.File]::ReadAllText("$PSScriptRoot/../$_")
    $changed = Set-DittoVersion $text "26.1227.1"
    $before = $text -split "\n"
    $after = $changed -split "\n"
    $different = @(0..($before.Count - 1) | Where-Object { $before[$_] -cne $after[$_] })
    $after.Count | Should -Be $before.Count
    $different.Count | Should -Be 1
    $after[$different[0]].TrimEnd() | Should -Be 'version = "26.1227.1"'
  }

  It "refuses text without a ditto version" {
    { Set-DittoVersion 'name = "ditto-core"' "26.1227.1" } | Should -Throw
  }
}
