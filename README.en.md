# winMoos

[简体中文](README.md) | **English**

Make an ordinary mouse wheel smoother: slow scrolling stays fine and controlled, fast scrolling accelerates automatically.

Windows 10 / 11 x64, open source (MIT). No drivers, no elevation by default; GitHub is contacted only when you manually check for updates or open the project / release pages.

> **Early preview**: the current version is `0.1.1`. Testing with real mice, across multiple apps, and over long runs is not complete, so it is not promised as a stable release. The official repository is [Uyoahz26/winMoos](https://github.com/Uyoahz26/winMoos). Download releases from the official Releases page, or build it yourself.

| Light theme | Dark theme |
|---|---|
| ![Light UI](assets/screenshots/light.png) | ![Dark UI](assets/screenshots/dark.png) |

Screenshots are standalone UI previews using a test configuration and show appearance only. The application UI and the other project documents (CONTRIBUTING, SECURITY, CHANGELOG) are currently in Chinese.

## Features

- **Smooth**: each wheel notch is split into continuous small steps instead of jumping several lines at once.
- **Speed acceleration**: the faster you scroll, the farther each notch scrolls; slow scrolling keeps the fine 1× distance.
- **Responsive**: direction changes respond immediately; pending scroll distance and tail duration are bounded, so it will not “keep scrolling after you stop”.
- **Quiet**: single-column Chinese-language UI, light / dark / follow system; advanced options are collapsed by default.
- **Always available, never in the way**: tray icon, `Ctrl+Alt+S` to pause at any time; closing the settings window releases it, with nothing left running as a background UI.

## Quick start

1. Build it yourself and run `target\release\winmoos.exe`; the release package is `winMoos-<version>-windows-x64.zip`, which you extract to a fixed directory and then run `winMoos.exe` from it. The repository does not include release binaries.
2. On first launch, Settings opens and the wheel is **not taken over by default**.
3. Pick a preset, turn on 「启用平滑」 (Enable smoothing) at the top right, and click 「应用」 (Apply).

Closing the Settings window leaves the background process running; right-clicking the tray icon lets you enable or disable it, open Settings, or exit. The portable version needs no installer, but its configuration is stored in `%APPDATA%\winMoos\config.json` rather than next to the exe; starting with Windows must be enabled manually.

The program **has no Authenticode code signature**, so Windows SmartScreen or security software may warn about an unknown publisher. Verify the source, check the release notes and checksums, or build it yourself; do not disable system protection just to run it.

> Use only one wheel-enhancement tool at a time. Before testing, exit similar tools such as SmoothScroll and SmoothWheel. LibreScroll's middle-button drag mode targets a different use case, but it is best to disable it first as well.

### Upgrade, downgrade and uninstall

To upgrade, follow these steps in order:

1. Back up the old exe and `%APPDATA%\winMoos\config.json`. Get the new package and `SHA256SUMS.txt` from the verified official Release, and check the archive hash with `Get-FileHash .\winMoos-<version>-windows-x64.zip -Algorithm SHA256`.
2. **Close all Settings windows and their processes, then exit the background process from the tray**, or run the old exe with `--shutdown`. Closing Settings is not the same as exiting the background process; a successful `--shutdown` only means the exit request was accepted and **does not mean the background process has ended**. Confirm in Task Manager that all winMoos processes have exited before replacing files.
3. Extract the new package completely into the same fixed directory, replacing `winMoos.exe` and the bundled documents / licenses; do not delete `%APPDATA%\winMoos`. Launch it, verify the version on the Settings page, and confirm that the existing configuration is preserved.

SHA-256 only verifies file consistency and **is not a substitute for publisher identity verification or code signing**. The official repository is [Uyoahz26/winMoos](https://github.com/Uyoahz26/winMoos); do not treat third-party download pages with the same name as official entry points.

If you move the program directory, start it in the new location, first turn off 「开机自动启动」 (Start with Windows) and click 「应用」 (Apply), then turn it on and Apply again to rewrite the path. Applying the previously enabled state alone does not guarantee the autostart path is corrected.

Configuration uses strict unknown-field validation (`deny_unknown_fields`); fields written by future versions may cause older versions to refuse to read the file. **Downgrade compatibility across arbitrary versions is not promised**; before rolling back, exit all processes and restore a configuration backup that matches the old version. Do not delete unrecognized fields and try to force a save over it.

To uninstall, first turn off 「开机自动启动」 (Start with Windows) and click 「应用」 (Apply), then close all Settings processes, exit the background process, and confirm it has terminated before deleting the program directory. The configuration can be kept; to erase personal settings, manually delete `%APPDATA%\winMoos` as well. If the program has already been deleted, remove only the autostart value named `winMoos` under `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run` for the current user; do not delete the entire key.

## Interface

A single-column grouped panel; light and dark themes share the same controls and typography. The top enable switch, background status, and bottom action bar stay visible; the middle settings area scrolls independently so every option remains reachable in a small window. Hover over long operation hints to see their full text.

| Area | Contents |
|---|---|
| Top | Enable switch, background status (Running / Paused / Error) |
| Presets | Fine / Balanced / Fast, changes scroll feel only |
| Feel | Smoothing duration, scroll distance, speed acceleration switch and strength, with the gain curve below |
| General | Horizontal scrolling, start with Windows, appearance |
| Advanced (collapsed) | Output pacing, direction and safeguards, excluded apps |
| Version & updates | Current version, manual update check, project / release page links |

Theme selection previews immediately; other changes take effect only after clicking 「应用」 (Apply); all options are saved only on Apply. The bottom bar shows a notice when there are unapplied changes. 「恢复默认」 (Restore defaults) resets only feel and output pacing; it does not change the enabled state, direction, exclusion list, or appearance.

「跟随系统」 (Follow system) reads the Windows app theme when Settings opens; after the system theme changes, reopen Settings to refresh it.

### Version and updates

The current version is shown at the end of the Settings page. The program requests GitHub Releases information from the official repository only when you click 「检查更新」 (Check for updates); startup, background running, and UI refreshes never check the network. Checks compare stable releases only and skip drafts and prereleases; when no stable release exists yet, that is stated explicitly. The program does not use a GitHub token and sends no configuration or input records; GitHub still receives normal network request information (such as source IP).

When a new version is found, you click to open the official Release page, then download manually and exit/replace following the steps above. **It never automatically opens web pages, polls in the background, downloads, installs, or executes update files.** Clicking project or release links launches the browser, whose network behavior is controlled by the browser itself. Being offline, rate limits, and check failures do not affect local wheel functionality.

### Tuning tips

| Parameter | Default | How to tune |
|---|---:|---|
| Smoothing duration | 100 ms | 60–80 ms feels more responsive; 120–160 ms feels softer |
| Scroll distance | 1.00× | If slow scrolling is still too fast, try 0.6–0.85× |
| Acceleration strength | 3.0× | If fast repeated scrolling goes too far, try 1.5–2.0× |
| Minimum interval (advanced) | 8 ms | If specific apps stutter, change to 16 ms |

Smoothing duration is a filter time constant, not an exact animation duration. Acceleration estimates speed from the total wheel delta within 200 ms (120 units per notch), not from the number of events, so high-resolution wheels are not over-accelerated.

## Configuration file

`%APPDATA%\winMoos\config.json`. Save through the UI, or close all Settings processes and exit the background process before editing it manually; changes to the file on disk are not hot-reloaded. Do not edit in multiple Settings windows at once, since an older window may overwrite newer settings; see Known issues below.

The advanced UI supports an exclusion list with one executable filename (such as `game.exe`) or absolute path per line; wildcards are not supported. Per-app policies live under `per_app` in the JSON:

```json
"per_app": {
  "example.exe": { "enabled": true, "min_interval_ms": 16, "min_delta": 8 }
}
```

The above is only a configuration example.

The configuration is limited to 64 KiB, with at most 128 entries each for the exclusion list and per-app table. Files that are malformed, oversized, contain unknown fields, or have out-of-range values are rejected on both read and save and are **never silently overwritten with defaults**; back up and repair the original file first, then click 「重新读取」 (Reload) in Settings. Saves use a unique temporary file in the same directory followed by an atomic replace.

## Compatibility and security boundaries

- Runs only in the current user session; installs no drivers, does not elevate by default, does not listen on network ports, and sends no telemetry. Network access is limited to the user-initiated actions above; there is no automatic update.
- Wheel events injected by itself and by other programs are passed through by default; Ctrl+wheel is passed through unchanged so common zooming is preserved.
- A normal-privilege process cannot reliably inject into higher-privilege windows: the background checks the integrity level of the foreground process and conservatively bypasses when it cannot check or the target has higher privileges. The UAC secure desktop is not supported.
- Fine-delta input that is not a whole multiple of 120 is passed through by default, reducing double-smoothing of touchpads. This is **not reliable device identification**: some touchpads emit whole multiples, and some high-end mice emit fine deltas. You can adjust this in 「放行精细输入」 (Pass through fine input) and observe with record mode. The first release does not identify multiple mice separately.
- Games, Remote Desktop, and programs that read input themselves may not work; add them to the exclusion list.
- Before output, both the foreground window and the window under the pointer are checked; switching apps, moving to another window, locking the screen, or going to sleep cancels the unsent tail. This is a safety tradeoff to prevent old input from scrolling into a new target.
- The input queue and animation state both have fixed caps. When the queue is full, the worker thread errors, or injection fails, takeover stops without infinite retries or catch-up bursts; after a failure, exit and restart the background process.
- Handles are cleaned up on exit; after a process crash, Windows removes its hooks. Memory exhaustion may terminate the process directly, and recovery from every system failure cannot be promised.
- The program has no code signing; SmartScreen and similar prompts do not prove safety and should not simply be ignored. See [SECURITY.md](SECURITY.md) for how to report security issues.

### Known issues

The following issues have not yet been reproduced and fixed in real input scenarios:

- **Input timestamp race**: while the worker advances the animation, the queue may just have received input with an earlier timestamp; the engine's backward-time guard may reset state, risking lost scroll distance.
- **Stale settings overwrite**: the Settings window saves a whole draft and lacks version-conflict checks for changes made in other windows or from the tray; clicking Apply in an old window may overwrite newer settings. Keep at most one Settings window; after changing settings from the tray, Reload before editing.
- **Foreground / target exclusion mismatch**: app exclusions and per-app policies use the foreground process, while the actual scroll target may be a non-foreground window under the pointer; adding an app to the exclusion list does not guarantee bypass in all such cases. Pause winMoos in sensitive or unsupported scenarios.

## Architecture

A single exe, split into two processes by run mode:

- **Background** (`src/runtime.rs`): Win32 message loop, low-level mouse hook, tray, fixed-capacity queue, animation thread, and a local named pipe protected by the current user's ACL.
- **Settings** (`src/ui.rs`): Rust + egui/eframe native window. Closing the window releases its UI/GPU resources without stopping the background; it does not poll the background or disk every frame.
- **Engine** (`src/engine.rs`): pure logic. Estimates speed from total wheel delta and maps it to a bounded gain; critically damped smoothing toward the target distance; symmetric quantization for positive and negative input. The first notch does not accelerate suddenly, and reversing direction restarts the estimate.
- **Icon** (`src/brand.rs`): the logo's geometry and colors are defined once. `build.rs` uses them to generate the Windows icon resource, and the Settings window and UI marks use the same data.
- **Configuration** (`src/config.rs`): validation, range limits, atomic save; corrupted files are never overwritten.

No source code was copied from Mac Mouse Fix or other wheel tools.

## Build

Requires Windows x64, Rust MSVC (toolchain version and rustfmt / Clippy components in `rust-toolchain.toml`), Microsoft C++ Build Tools, and the Windows SDK. Installing the toolchain and fetching Cargo dependencies for the first time requires network access.

```powershell
# Run from the project root; the script locates MSVC
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build.ps1 -Action verify
```

`verify` runs rustfmt check, Clippy (warnings treated as errors), unit tests, and the Release build in order. The output is `target\release\winmoos.exe`, with the CRT statically linked and no separate VC++ runtime required.

After modifying `Cargo.toml`, run `-Action sync` once to update `Cargo.lock`; all other operations pass `--locked`.

### Portable package and release

```powershell
# Runs full verify first by default; third-party licenses are generated by cargo-about
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package.ps1
```

Output defaults to `artifacts\<version>\`, and `-OutputRoot` sets a different root directory. `cargo-about` is pinned to `0.9.3` and uses the user cache by default; `-CargoAboutPath` selects a different tool path. If it is not installed, explicitly run `scripts\install-release-tools.ps1` first to download and verify the tool (this installation command requires network access). Packaging is offline by default and fails explicitly if tools or license data are missing; `-AllowNetwork` allows network access only for this build / license generation and does not install missing tools automatically. `-VerifyOnly` only verifies an existing package without rebuilding (see the script for parameter details). The artifact contains no user configuration, diagnostics, or `target` directory, uses an isolated output directory, and does not silently overwrite an existing package for the same version:

```text
winMoos-<version>-windows-x64.zip
  winMoos.exe
  README.md
  README.en.md
  CHANGELOG.md
  LICENSE
  THIRD-PARTY-LICENSES.html
SHA256SUMS.txt                 # SHA-256 of the final zip
```

The application version comes from `package.version` in `Cargo.toml` using SemVer, with suffixes such as `-rc.N` for prereleases; the CLI, UI, and Windows file version are all generated from it. After a version change is pushed to `main`, the Release workflow automatically creates the `v<version>` tag and a Draft Release after full verification and packaging pass; a maintainer still needs to review and publish it manually. See [CONTRIBUTING.md](CONTRIBUTING.md) for the complete steps.

## Diagnostics and tests

```powershell
.\target\release\winmoos.exe --version       # Show the built version
.\target\release\winmoos.exe --settings      # Open Settings only
.\target\release\winmoos.exe --status        # Print background status
.\target\release\winmoos.exe --shutdown      # Ask the background process to exit cleanly
.\target\release\winmoos.exe --selftest      # Engine simulation; injects no scrolling into the desktop
.\target\release\winmoos.exe --record        # Observe raw input only; never swallows events
```

```powershell
# Window smoke test with an isolated config directory: IPC, config round-trip, light/dark themes, toggle window, exit
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\smoke.ps1
```

## License

This project is licensed under the [MIT License](LICENSE).

Third-party dependencies and fonts retain their respective licenses; this project's MIT license does not replace their terms. The release package includes `THIRD-PARTY-LICENSES.html`, generated by cargo-about from locked dependencies with embedded font notices added; dependency versions are in `Cargo.lock`, and original licenses and notices are in the LICENSE / NOTICE files shipped with each dependency package.
