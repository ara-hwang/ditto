# Signing Ditto Rust releases

Unsigned installers make Windows SmartScreen warn "Windows protected your PC".
The release workflow (`.github/workflows/rust-release.yml`) signs `ditto.exe`
and the installer with `scripts/Sign-Windows.ps1` when a certificate is set,
and skips signing otherwise, so releases keep working before one exists.
Pull request CI never signs.

## What the repository owner sets up

Getting a certificate is the owner's step; nothing in this repository buys or
requests one. Two common routes:

1. **An Authenticode code-signing certificate** from a certificate authority
   (OV or EV). It must be exportable as a `.pfx` with its private key for the
   workflow below. Many CAs now issue keys only on hardware tokens or cloud
   HSMs; those need the CA's own signing tool instead of a `.pfx`, and the
   `Sign-Windows.ps1` step would be replaced by that tool.
2. **SignPath Foundation** offers free signing for open-source projects that
   meet its rules. After the project is accepted, signing runs through
   SignPath's GitHub action instead of a `.pfx`; the step that calls
   `Sign-Windows.ps1` would be replaced by SignPath's action.

## Secrets for the `.pfx` route

In GitHub › Settings › Secrets and variables › Actions:

| Name | Kind | Value |
| --- | --- | --- |
| `WINDOWS_CERTIFICATE_PFX_BASE64` | secret | The `.pfx`, base64-encoded: `[Convert]::ToBase64String([IO.File]::ReadAllBytes("cert.pfx"))` |
| `WINDOWS_CERTIFICATE_PASSWORD` | secret | The `.pfx` password |
| `WINDOWS_TIMESTAMP_URL` | variable, optional | Timestamp server; defaults to `http://timestamp.digicert.com` |

With those set, the next tagged release signs both files with SHA-256 and a
timestamp, then checks each with `signtool verify /pa`. A wrong password or an
expired certificate fails the release instead of shipping an unsigned file.

## Update check

Ditto checks `https://api.github.com/repos/ara-hwang/ditto/releases/latest`
two minutes after it starts and then once a day. The request carries only a
generic `Ditto-Update-Check` user agent. When a newer, non-prerelease version
is published, the tray icon shows a balloon that opens the release page.
Options › Advanced › "Check for new Ditto versions once a day" turns it off.
Nothing is downloaded or installed by Ditto itself.
