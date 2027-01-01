<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty File Compressor: Create and verify compressed archives"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty File Compressor</h1>
<p align="center">
  <a href="https://github.com/rusty-win-tools/FileCompressor/actions/workflows/windows.yml"><img src="https://github.com/rusty-win-tools/FileCompressor/actions/workflows/windows.yml/badge.svg?branch=main" alt="Windows CI and release"></a>
  <a href="https://github.com/rusty-win-tools/FileCompressor/actions/workflows/security.yml"><img src="https://github.com/rusty-win-tools/FileCompressor/actions/workflows/security.yml/badge.svg?branch=main" alt="Repository security"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>
<p align="center"><a href="#windows-downloads">Install</a> &middot; <a href="#make-an-archive">Make an archive</a> &middot; <a href="#build-and-test">Build</a> &middot; <a href="https://github.com/rusty-win-tools/FileCompressor/blob/main/docs/images/icon.ico?raw=true">Windows icon</a></p>

Create a ZIP or TAR.GZ from several files and folders, preview the exact archive paths, and see how much space you saved. The app reads back and verifies every entry before saving. It never deletes your originals or replaces an existing archive.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/FileCompressor/releases/latest/download/FileCompressor-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/FileCompressor/releases/latest/download/FileCompressor-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/FileCompressor/releases/latest/download/FileCompressor-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/FileCompressor/releases/latest/download/FileCompressor-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty File Compressor** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the **entire ZIP** into a new folder and run `FileCompressor.exe`. Keep `rusty-filecompressor-engine.exe`, the runtime, resources and subfolders together.

Both formats contain the WinUI 3 app, its local Rust engine, .NET and the Windows App SDK.
`FileCompressor.exe` alone is not a portable copy. To check the download in PowerShell, run
`Get-FileHash .\FileCompressor-windows-x64.msi -Algorithm SHA256`, replacing the filename with your MSI or ZIP.
Compare the hash with the entry in [SHA256SUMS.txt](https://github.com/rusty-win-tools/FileCompressor/releases/latest/download/SHA256SUMS.txt) from the same release.

No administrator privileges, account or separate compression utility are needed.

Use Windows 10 or 11 with a working graphics driver. The app needs read access to the sources and enough space for the complete archive in the destination folder.

## Make an archive

1. Drop files and folders on the window or choose **Add files** (`Ctrl+O`) and **Add folders** (`Ctrl+Shift+O`). **Remove** and **Clear** only change the selection.
2. Choose **Keep folders** to keep each selected name at the root, including subfolders and empty folders. **Files only** flattens the files into one level and omits folders. Select **Preview** (`Ctrl+F`) to search the archive paths. Hover to check a source, or select a row to copy the archive path.
3. Choose **ZIP** for broad compatibility, or **TAR.GZ** for a single compressed stream. Level 1 favors speed, 6 is balanced, and 9 favors size. Media and already-compressed files can grow.
4. Choose a destination **outside** all selected folders and enter a new name. The format extension is added automatically. Choose **Create archive** (`Ctrl+Enter` on Create). Use `Esc` to cancel. Work runs in the background; closing the app requests cancellation and waits for cleanup.
5. After verification, compare the original and archived sizes and select **Show in Explorer**. `Ctrl+R` refreshes the preview after changes; `Ctrl+B` toggles the sidebar.

## Safety and limitations

- File processing is offline. No telemetry, cloud service, or source history. The shared UI keeps appearance and a session lock under `%LOCALAPPDATA%\Rusty\FileCompressor.WinUI`. The app does not control Windows or third-party sync software; choose local, trusted folders.
- Hidden files are included. Overlapping selections, case-insensitive or Unicode-normalized name collisions, unsafe Windows names, non-Unicode names, UNC/device paths, symbolic links, junctions and other reparse points (including some cloud placeholders) stop the operation. Choose regular local copies or a smaller selection. Close writers to locked files.
- The preview is rescanned before packing. Changes to paths, sizes or modification times can require a refresh. This is not a point-in-time filesystem snapshot. Leave sources and the destination undisturbed while it runs.
- A working `.rusty-*.part` file is created beside the destination. The app checks names, types, sizes and SHA-256 digests by decompressing the output, then publishes it without overwriting. Cancellation or failure normally removes the working file. A system crash can leave a partial file. Disk operations already in progress may take time to stop.
- Limits: 2,048 selected roots; 100,000 visited items, including folders; 64 levels; archive paths up to 2,048 UTF-8 bytes; a 32 MiB budget for source and archive names. Long paths and ZIP64 support vary by extractor.
- Creation only. **Not encrypted** and not a Windows system backup. Archives store ordinary file contents and basic modification times, not permissions, links or alternate streams. ZIP timestamps use UTC wall time with DOS precision and range; extractors may show different local times.

## App updates

**App updates > Check for updates** compares this copy with the latest stable release on GitHub.
Turn on **Check automatically** for daily checks while the app is open and an in-app notice for each new version.
Checks are optional and off by default. They request only this app's public release address, never upload
your files or install anything. Check preferences and results are saved locally.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

To reuse inputs, drop them into the app first. **Attach last drop** adds up to
64 local paths to a draft. Saving records the paths in plain text, not the files
or unsaved changes. Review the list and use **Open inputs in this view** to send
it through the normal drop handler. Existing format and item limits still apply.
Removing a workset never removes source files.

From Hub or a shortcut, `FileCompressor.exe --handoff "C:\Example\input"` routes local
paths through the same import flow at startup. Use supported input types only.

## WinUI 3 and local builds

The Windows downloads use WinUI 3 and a local Rust engine. Settings and
Worksets live in `%LOCALAPPDATA%\Rusty\FileCompressor.WinUI`, separate from the classic app.

For a framework-dependent build, use the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyFileCompressor.csproj -c Release -r win-x64 -p:Platform=x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `FileCompressor.exe` in the build output. Keep `rusty-filecompressor-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

For a self-contained build, run `.\release.ps1` from the repository root.
It checks the Rust engine, publishes the WinUI project and verifies the ZIP
under `dist`. The root Cargo project also contains the classic interface.
GitHub Actions builds x64 and ARM64, checks the installers against the ZIPs,
and publishes both formats and checksums only for the PR merge at the tip of `main`.

## Build and test

Install stable Rust for the Windows MSVC toolchain, Visual Studio C++ Build Tools and the Windows SDK (including the resource compiler). Add the matching Rust target and MSVC libraries for a cross-build. From this directory in PowerShell:

```powershell
cargo fmt --all --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
.\release.ps1
# Or target a specific architecture:
.\release.ps1 -Architecture arm64
```

The release script produces the self-contained WinUI ZIP under `dist`. Cross-compiled tests must also be run on the target architecture. Tests use synthetic local files and never contact a service.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 10 SDK:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks every installed file against the ZIP before writing
the MSI to `dist`.
