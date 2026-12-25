# Changelog

All notable changes to **Rustdows** are documented in this file.

## v0.8.9

### Added
- **Themed `Win+Tab` Task View & native virtual desktops (`topbar`):**
  - Dual backend: real Windows virtual desktops (`IVirtualDesktopManager` + registry) when Explorer is active, and pure-Rust workspaces (up to 9 desktops) when running under `rs-shell`.
  - Theme-matched full-screen overlay for **Oxid (Liquid Glass)**, **Windows 11 (Fluent+)**, and **Windows 10** with blurred backdrop, live DWM thumbnails for active desktop windows, cached snapshots for off-desktop windows, and uncapped `DwmFlush()` spring animation.
  - Full mouse & keyboard controls: drag window cards onto desktops, inline themed context menu, mouse wheel desktop switching, `Ctrl+Win+Left/Right/D/F4`, `Delete`, `Enter`, `Esc`, and `topbar --preview taskview`.
  - Crash/exit window safety: hidden off-desktop HWNDs (+ PIDs) are persisted to `%LOCALAPPDATA%\Rustdows\hidden-workspaces.txt` and automatically restored on shutdown or next startup.

### Fixed
- Completed repository rebranding across `README.md`, `README.tr.md`, `SECURITY.md`, and `CONTRIBUTORS.md`, embedded setup screenshot (`docs/screenshots/setup.png`), and added missing Traditional Chinese (`tw:`) translations so `scripts/check-zh-tw.py` passes cleanly.

## v0.8.8 (Initial Rustdows Public Release)

### Added
- Rebranded full suite and installer to **Rustdows** (`Rustdows-Setup.exe`, `rustdows-common`, `%ProgramFiles%\Rustdows`, `%ProgramData%\Rustdows`, `HKLM\...\Uninstall\Rustdows`).
- Standalone `Rustdows-Setup.exe` wizard with **Windows 10** / **Windows 11** profile selector and **Full install**, **Safe tools**, and **Custom install** modes.
- Optional **Oxid** Apple-style glass dock toggle and **rust-explorer** shell replacement toggle on setup page 1.
- Automatic native monitor resolution detection (1080p, 1440p, ultrawide, 4K) for procedural static wallpaper generation.
- Optional **FrameRust** MIT Open Catalog static and live scene support (`aurora-borealis`, `orbital-constellation`, `bokeh-drift`, `synthwave-horizon`, `minimal-horizon-clock`, `audio-eclipse`).
- PE `VERSIONINFO` metadata (`Rustdows Setup`, `0.8.8`, `Rustdows-Setup.exe`) and GitHub Actions release workflow (`release.yml`).

### Fixed
- **Wallpaper Engine compatibility:** default installs never touch or overwrite your wallpaper; `rs-wallpaper`, `rs-shell`, and `frame_catalog::activate_frame_rust` automatically step aside whenever `wallpaper64.exe`, `wallpaper32.exe`, or `webwallpaper32.exe` is running.
- Reduced restore-point (`Checkpoint-Computer`) blocking timeout from `120 s` to `15 s` with detailed `install.log` tracing.
- Uncapped native `DwmFlush()` + hardware QPC VSync frame pacing across `topbar`, `rust-explorer`, `rust-settings`, and `rtaskmgr-win32`.
- Built-in Apple-style region snip/markup (`topbar --clip`) and `photoview --edit`.
- Force-delete unlock engine in `rust-explorer` for locked files/folders.
