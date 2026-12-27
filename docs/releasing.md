# Releasing Ditto Rust

## Version

A release is numbered by its date: `YY.MMDD.R`. The first release on
December 27, 2026 is `v26.1227.1`, and a second one that day is `v26.1227.2`.

- The date is the date in Korea (Asia/Seoul), wherever the script runs.
- January to September have no leading zero, because Cargo rejects one:
  January 5, 2027 is `27.105.1`, not `27.0105.1`. The order still holds,
  since 105 is lower than 1231.
- `R` is one more than the highest `R` among the tags of that date.
- The version changes only when a release is made, not in feature or fix PRs.
- Releases up to `0.0.2` used the old numbers. The [update check](update-check.md)
  offers only a higher version, so there is no way back to `0.x` after the
  first dated release.

## Release

On Windows, with a clean `master` that matches `origin/master`:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\Release.ps1 -DryRun   # only show the version
powershell -ExecutionPolicy Bypass -File scripts\Release.ps1           # release
```

The script sets the version in `app/Cargo.toml` and `Cargo.lock`, commits,
tags, and pushes `master` and the tag together. It asks before pushing; `-Yes`
skips the question. The tag starts `.github/workflows/rust-release.yml`, which
checks that the tag and both files agree, runs the tests, builds the installer,
and publishes the release.

If that workflow fails, re-run it. If the code needs a fix, delete the tag
(`git push --delete origin v26.1227.1`, `git tag -d v26.1227.1`), and the
release if one was created, then run the script again on the fixed commit. On
the same day it reuses the number.
