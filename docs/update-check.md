# Update check

Ditto checks `https://api.github.com/repos/ara-hwang/ditto/releases/latest`
two minutes after it starts and then once a day. The request carries only a
generic `Ditto-Update-Check` user agent. When a newer, non-prerelease version
is published, the tray icon shows a balloon that opens the release page.
Options › Advanced › "Check for new Ditto versions once a day" turns it off.
Nothing is downloaded or installed by Ditto itself.
