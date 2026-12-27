# [Ditto - Clipboard Manager](https://github.com/sabrogden/Ditto/releases/download/3.25.113.0/DittoSetup_3_25_113_0.exe)

![GitHub Downloads (all assets, latest release)](https://img.shields.io/github/downloads/sabrogden/Ditto/latest/total) ![GitHub commits since latest release](https://img.shields.io/github/commits-since/sabrogden/Ditto/latest) ![GitHub contributors](https://img.shields.io/github/contributors/sabrogden/Ditto)



[Help/Wiki](https://github.com/sabrogden/Ditto/wiki)&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;[Forums](https://github.com/sabrogden/Ditto/issues)&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;[Donate](https://www.paypal.com/donate/?item_name=Donation+to+Ditto&cmd=_donations&business=sabrogden%40gmail.com&Z3JncnB0=)&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;[Beta](https://ditto-cp.sourceforge.io/beta/)&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;[Source](https://github.com/sabrogden/Ditto)&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;&nbsp; &nbsp; &nbsp; &nbsp; &nbsp;[History](https://github.com/sabrogden/Ditto/releases)

Ditto is an extension to the standard windows clipboard. It saves each item placed on the clipboard allowing you access to any of those items at a later time. Ditto allows you to save any type of information that can be put on the clipboard, text, images, html, custom formats.


1. [Installer](https://github.com/sabrogden/Ditto/releases/download/3.25.113.0/DittoSetup_3_25_113_0.exe)
2. [Portable](https://github.com/sabrogden/Ditto/releases/download/3.25.113.0/DittoPortable_3_25_113_0.zip)
3. [Chocolatey](https://chocolatey.org/packages/ditto/3.23.124.0) choco install ditto
4. [Chocolatey Portable](https://chocolatey.org/packages/ditto.portable/3.23.124.0) choco install ditto.portable
5. [Winget](https://winget.run/pkg/Ditto/Ditto) winget install -e --id Ditto.Ditto
6. [Windows Store App](https://www.microsoft.com/en-us/store/p/ditto-cp/9nblggh3zbjq)  


## Basic Usage

1. Run Ditto
2. Copy things to the clipboard, e.g. using Ctrl-C with text selected in a text editor.
3. Open Ditto by clicking its icon in the system tray or by pressing its Hot Key which defaults to Ctrl + ` – i.e. hold down Ctrl and press the back-quote (tilde ~) key.
4. Double click or press enter on the item to paste it to the previous window.

## Local First
- No login
- No cloud
- No telemetry

## Rust + GPUI preview

Build with stable Rust and the MSVC C++ build tools on Windows: `cargo build --release --locked`.
Run `target\release\ditto.exe`. The app starts in the system tray.
The daily update check is described in [docs/update-check.md](docs/update-check.md).
Releases are numbered by date, as [docs/releasing.md](docs/releasing.md) explains.

1. Copy text, rich text (HTML or RTF), an image (DIB or PNG), or files from Explorer.
2. Press **Ctrl + backtick** (the key below Esc on a US keyboard), or choose **Show Quick Paste** from the tray icon.
3. Type to search recent clips, use **↑ / ↓** to select one, then press **Enter** to paste into the previous window. **Esc** closes the popup without pasting.
4. To stop recording clipboard changes, choose **Quit Ditto** from the tray icon.

In Quick Paste, open the **Search** menu to choose which fields to search
(description, full text, or Quick Paste text), choose **Contains Text**,
**Wildcard**, or **Regular Expression**, and filter to starred clips.
Wildcard searches support `*`, `_` (one character), quoted phrases, and
`AND`, `OR`, and `NOT`. Prefix a query with `/f ` for full text or
`/q ` for Quick Paste text. Right-click a clip to star it or set its Quick Paste text.

For **portable mode**, put `ditto.exe` in a writable folder and create an
extensionless file named `portable` beside it before launching. Ditto creates
`settings.json`, `history.sqlite3`, and any automatic backups in that folder
instead of `%LOCALAPPDATA%\DittoRust`. Quit Ditto before moving the folder.

In **Options → General → Theme**, choose **Follow Windows theme**, **(Ditto)**, or
one of the original Ditto themes. **Apply** updates Quick Paste without restarting.
To use another original Ditto theme, click **Open Themes Folder**, copy its
`.xml` file into the folder, and reopen Options to select it. Ditto also scans
a `Themes` folder next to its executable.

Quick Paste keeps all supported formats from each copy and restores them together, so the
destination application can choose the format it supports. Clipboard history is stored unencrypted in
`%LOCALAPPDATA%\DittoRust\history.sqlite3`; it is separate from the C++ Ditto database.
Quit the Rust app before deleting that file to clear its history. Windows can block
automatic paste into a more privileged app; in that case, paste manually from the clipboard.

Errors and crashes are written to `Ditto.log` in the same folder; **Options → Advanced →
Open Error Log** shows it. When it passes 1 MB it is renamed to `Ditto.log.old`.

## Windows Code-Signing Policy
Free code signing on Windows binaries provided by SignPath.io, certificate by SignPath Foundation.
<br>
<br>

<img src="ditto.gif">

