<p align="center"><img src="assets/logo.svg" alt="Rustdows" width="112"></p>

<h1 align="center">Rustdows</h1>

<p align="center"><b>Your Windows, rebuilt in native Rust.</b><br>Uncapped high-refresh taskbar &amp; Oxid glass dock, fast Explorer replacement, NTFS search, Task Manager, Settings, and crisp utility apps — zero .NET, zero Electron.</p>

<p align="center">
  <a href="https://github.com/favdrizz/Rustdows/releases/latest"><img src="https://img.shields.io/github/v/release/favdrizz/Rustdows?style=for-the-badge&logo=github&label=release&color=B7410E" alt="Latest release"></a>
  <a href="https://github.com/favdrizz/Rustdows/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/favdrizz/Rustdows/build.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=build" alt="Build"></a>
  <a href="https://github.com/favdrizz/Rustdows/issues"><img src="https://img.shields.io/github/issues/favdrizz/Rustdows?style=for-the-badge&color=0078D4" alt="Issues"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078D4?style=for-the-badge" alt="Windows 10 | 11 x64">
  <img src="https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-555?style=for-the-badge" alt="License">
</p>

<p align="center">
  <b>English</b> ·
  <a href="README.tr.md">Türkçe</a> ·
  <a href="https://github.com/favdrizz/Rustdows/releases/latest">Download</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="https://github.com/favdrizz/Rustdows/issues">Issues</a> ·
  <a href="NOTICE">Credits</a>
</p>

<p align="center"><img src="docs/screenshots/setup.png" alt="Rustdows Setup wizard showing Windows 10/11 profile cards, install modes, and optional features" width="680"></p>

---

## Highlights

- **Uncapped high-refresh motion** — Native `DwmFlush()` + hardware `QueryPerformanceCounter` frame pacing synchronized across `topbar`, `rust-explorer`, `rust-settings`, and `rtaskmgr-win32` (no 60 Hz or 180 Hz ceiling).
- **Windows 10 & Windows 11 Setup Wizard** — Single self-contained `Rustdows-Setup.exe` with:
  - **Windows 10** (left-aligned classic dark bar) or **Windows 11** (centered Fluent+ bar) profile selection.
  - **Full install**, **Safe tools (replaces nothing)**, or **Custom install** modes.
  - Optional toggles for **Oxid** (Apple-style magnifying glass dock), **rust-explorer** shell replacement, and **FrameRust** default/live wallpapers.
- **Zero Wallpaper Engine interference** — Default setup never modifies your desktop wallpaper. `rs-wallpaper`, `rs-shell`, and the FrameRust bridge automatically step aside whenever Wallpaper Engine (`wallpaper64.exe`, `wallpaper32.exe`, `webwallpaper32.exe`) is running.
- **4K-aware procedural wallpapers (optional)** — Renders built-in static and FrameRust MIT catalog scenes at your monitor's true physical resolution (1080p, 1440p, ultrawide, 4K).
- **Built-in snip, markup & photo editor** — Apple-style region capture (`topbar --clip`) routed directly into `photoview --edit`.
- **Force-delete file manager** — `rust-explorer` handles stubborn locks with clean rollback/safety.
- **Reversible by design** — Settings, shortcuts, registry overrides, and services are backed up before changes and restored on uninstall.

> [!WARNING]
> Rustdows can hide the Windows taskbar, disable Windows Search, and optionally replace Explorer as the shell. Release binaries are currently unsigned, so Windows SmartScreen may show a warning. Always review the options in `Rustdows-Setup.exe` before installing.

## Install

1. Download **`Rustdows-Setup.exe`** from [GitHub Releases](https://github.com/favdrizz/Rustdows/releases/latest) (verify with `Rustdows-Setup.exe.sha256` if desired).
2. Run as administrator, choose your **Windows 10** or **Windows 11** profile and install mode, tick any optional features, and click **Install**.
3. **CLI support:**
   ```powershell
   .\Rustdows-Setup.exe list
   .\Rustdows-Setup.exe install all --dry-run --json
   .\Rustdows-Setup.exe install all --win11 --oxid --yes
   ```

## Uninstall

Any of the following removes Rustdows and restores stock Windows components:
- Open `Rustdows-Setup.exe` (or `C:\Program Files\Rustdows\Rustdows.exe`) → click **Remove Rustdows** → **Remove all**.
- **Windows Settings → Apps → Installed apps → Rustdows → Uninstall**.
- Elevated PowerShell / CMD:
  ```powershell
  & "C:\Program Files\Rustdows\Rustdows.exe" rollback --yes
  ```

## Build from source

Requires Windows 10/11, Rust toolchain (`1.85+`), and MSVC build tools.

```powershell
git clone https://github.com/favdrizz/Rustdows.git
cd Rustdows

# Build all plugins into payload\ and embed them into the standalone installer
powershell -ExecutionPolicy Bypass -File scripts\build-all.ps1
Copy-Item -Force target\release\rustdows.exe Rustdows-Setup.exe

# Run clippy (-D warnings) and tests across both workspaces
powershell -ExecutionPolicy Bypass -File scripts\check.ps1
```

### Signed auto-updates (maintainers)
Generate your own Ed25519 key pair with `cargo run -p rustdows-sign -- keygen update-key.pub`, place the **public** key in `update-key.pub`, and add the contents of `%USERPROFILE%\.rustdows\update-signing.key` as the `RUSTDOWS_SIGNING_KEY` GitHub Actions secret (never commit the private key). Tagged releases automatically publish `manifest.txt` and `manifest.sig` when that secret is configured.

## License & Credits

Maintained by [@favdrizz](https://github.com/favdrizz) and distributed under **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

Upstream attributions and third-party notices are listed in [NOTICE](NOTICE) and [CONTRIBUTORS.md](CONTRIBUTORS.md).
