# Changelog

All notable changes to **Rustdows** are documented in this file.

## v1.0.2

### Fixed
- **Live Wallpaper Switching & Desktop Lock (`common`, `plugins/rs-wallpaper`, `plugins/topbar`, `plugins/rust-explorer`, `plugins/rust-settings`, `src/install`):**
  - **External `frame-rust` Coexistence (`common/src/live_wallpaper.rs`, `plugins/rs-wallpaper/src/main.rs`, `plugins/rust-settings/src/live.rs`):** Added `external_frame_rust_playing()` (`frame-tools.exe`) and `should_run_player_ext(...)` so `rs-wallpaper.exe --player` immediately yields and exits instead of pinning its window on top of `FrameRustWallpaperWindow_1`. Clicking a scene/video inside `Rustdows FrameRust` cleanly deactivates external `frame-rust` to take over.
  - **Desktop Host Selection & In-Place Scene Hot-Swap (`plugins/rs-wallpaper/src/main.rs`):** Fixed `find_classic` to match only real `WorkerW` owners with sibling windows `>= 320×240` (skipping `136×39` utility `WorkerW` stubs), aligned `pick_host_candidate` with `frame-rust 3.9.0` (embedding behind `SHELLDLL_DefView` on both `rs-desktop` and Win11 24H2+/26H2 regardless of `WS_EX_NOREDIRECTIONBITMAP`), sent `0x052C` to `rs-desktop` to trigger `check_live`, added `WS_CLIPSIBLINGS | WS_CLIPCHILDREN`, allowed `WM_PLAYER_RELOAD` across UIPI (`ChangeWindowMessageFilterEx`), and hot-swapped animated scenes in place without destroying the surface window.
  - **VSync Surface-Switch Race (`common/src/vsync.rs`):** Reset `slot.pending` inside `record_request` whenever a slot's `hwnd` changes or reactivates so destroyed windows never leave VSync stuck.
  - **De-Elevation & Split-Admin `%APPDATA%` Safety (`plugins/topbar/src/activate.rs`, `plugins/rs-wallpaper/src/ui.rs`, `src/install/wallpapers.rs`, `src/install/explorer.rs`):** Launched `.lnk` shortcuts and `explorer.exe` fallback with the desktop user's normal token (`launch::new_instance` / `launch::executable_args`), self-re-launched elevated `rs-wallpaper.exe --ui` with `--unelevated`, avoided overwriting active user `wallpaper.txt` entries on update while granting `*S-1-5-32-545:(OI)(CI)M` ACLs, and removed elevated `explorer.exe rs-overlay.lnk` fallbacks.
  - **Dual-`Progman` Z-Order Guard (`plugins/rust-explorer/src/desk.rs`):** Sinks empty Explorer `"Program Manager"` `Progman` stubs above `rs-desktop` to `HWND_BOTTOM` so external wallpaper engines always discover `rs-desktop`.
- **Topbar Oxid Liquid Glass Flicker & Quick Settings Slider Offset (`common/src/dwrite.rs`, `plugins/topbar`):**
  - **Volume & Brightness Slider Alignment (`plugins/topbar/src/slider.rs`, `fly.rs`, `fly/draw/mac.rs`):** Removed the classic `46 px` percentage-label inset from Oxid glass capsule slider hit-testing, expanded the clickable hit rect across both rounded caps, kept the drawn knob diameter locked to `sc(30)` across fractional DPI scales, and matched classic slider drag insets to `fly::draw::track`.
  - **Liquid Glass Zero-Opacity & Premultiplied Alpha (`plugins/topbar/src/liquid.rs`, `paint.rs`, `mac.rs`, `anim.rs`, `main.rs`):** Skipped unnecessary `SetWindowDisplayAffinity` backdrop captures and WGPU glass passes when `bar-opacity` is `0%`, fixed premultiplied Porter-Duff `SrcOver` wash blending and GDI/DirectWrite alpha handling so translucent/transparent docks never flash opaque black blocks or dark glyph fringes, and ignored desktop hosts, own flyouts, and tool/no-activate overlays in dock backdrop overlap checks.
  - **Dock Width Stability, Timer Isolation & Fullscreen Guards (`common/src/dwrite.rs`, `plugins/topbar/src/geometry.rs`, `mac.rs`, `placement.rs`, `fullscreen.rs`, `drop_target.rs`, `paint.rs`, `main.rs`):** Added `measure_text_tabular` and drew/measured the Oxid dock clock with OpenType tabular figures (`tnum`), flushed layered dock width resizes synchronously via `RedrawWindow(..., RDW_UPDATENOW)`, split the colliding Timer `45` into distinct IDs (`HOST_TIMER = 45`, `CHROME_SYNC_TIMER = 48`, `DROP_REST_TIMER = 49`), kept auto-hidden width adjustments on `resize_bar_only`, and excluded `QUNS_BUSY`, live wallpaper hosts, and non-topmost `WS_EX_NOACTIVATE` overlays from falsely triggering fullscreen suppression.

## v1.0.1

### Added & Fixed
- **Built-in Animated FrameRust Wallpapers Working Out of the Box on Fresh PCs (`plugins/rs-wallpaper`, `common`, `plugins/rust-settings`, `src`):**
  - **Win11 24H2/25H2/26H2 Visibility Fix (`plugins/rs-wallpaper/src/main.rs`):** Added `WS_EX_LAYERED` + `SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA)` on `Kind::Scene` child windows so DWM allocates a real redirection surface behind `SHELLDLL_DefView` under Raised Desktop `Progman` (`WS_EX_NOREDIRECTIONBITMAP`), keeping `Kind::Video` unlayered for `IMFMediaEngine`.
  - **Dual-`Progman` & Self-Healing Host Selection (`plugins/rs-wallpaper/src/main.rs`):** Enumerates all top-level `Progman` windows, prefers visible `rs-desktop`'s child `WorkerW`, skips empty `Program Manager` stubs, supports Win11 24H2+ Raised Desktop (`insert_after: SHELLDLL_DefView`) and classic sibling `WorkerW` (`SW_SHOWNA`), and automatically recreates/re-orders surfaces if the desktop host changes.
  - **Zero Static `mfplat.dll` Import (`plugins/rs-wallpaper/src/main.rs`):** Loads `mfplat.dll` (`MFStartup`, `MFShutdown`, `MFCreateAttributes`) lazily via `LoadLibraryExW` only when playing a `Kind::Video` file, so all 6 animated pure-Rust scenes run cleanly on Windows N/KN and stripped gaming ISOs.
  - **Standalone `Rustdows FrameRust` Gallery UI (`plugins/rs-wallpaper/src/ui.rs`, `build.rs`):** Added a single-instance dark Fluent/Oxid gallery (`--ui`) with live animated 3×2 scene previews, header controls (`Hız`, `Oyunlarda Duraklat`, `Video Ekle…`, `Canlıyı Kapat`), static OS theme chips, custom video picker, custom multi-size Aurora icon, and Start Menu shortcut.
  - **Instant Reload IPC & Split-Admin UAC Environment (`common/src/live_wallpaper.rs`, `launch.rs`, `eco.rs`):** Added `RustdowsWallpaperCtl` (`HWND_MESSAGE`) + `WM_PLAYER_RELOAD` notifications on `Live::save()`/`off()`, added `CreateEnvironmentBlock` + null cwd in `as_session_user()` so split-admin launches resolve the desktop user's `%APPDATA%`, and added `rs-wallpaper.exe` / `frame-rust.exe` to `eco::KEEP`.
  - **Settings & Setup Defaults (`plugins/rust-settings`, `src/profile.rs`, `src/ui.rs`, `src/install`):** Enabled built-in FrameRust live wallpapers by default on fresh PCs when Wallpaper Engine is not running, synced both `rustdows-wallpapers\rs-wallpaper.exe` and `rust-settings\rs-wallpaper.exe` on install, passed `--player` to headless autostart/launches, kept Wallpaper Engine strictly hands-off when running, and promoted live FrameRust scenes right below static OS defaults in Settings.

## v1.0.0

### Added & Fixed
- **Dedicated Real-Time MMCSS `"Pro Audio"` Capture Engine (`plugins/rustdows-studio/src/audio_rt.rs`, `audio.rs`, `plan.rs`):**
  - Decoupled all WASAPI loopback and microphone capture onto a dedicated `rustdows-audio-rt` thread promoted to Windows MMCSS `"Pro Audio"` (`AVRT_PRIORITY_CRITICAL` via dynamic `avrt.dll` with `THREAD_PRIORITY_TIME_CRITICAL` fallback), synchronized with the capture loop via a monotonic `SharedClock`. Video stalls, Alt+Tab transitions, or DXGI `ACCESS_LOST` events can no longer interrupt or stretch game audio.
  - Added `IMMNotificationClient` endpoint notifications for `0 ms` default playback/microphone hot-swap detection (USB/Bluetooth headsets, HDMI monitors, speakers), event-driven `AUDCLNT_STREAMFLAGS_EVENTCALLBACK` packet waking with polling fallback, and non-blocking `PendingProcessLoopback` activation.
  - Added Smart Auto multi-output capture (`pick_secondary_loopback_id` + `mix_to_pcm16_with_aux`) so dual-output setups (speakers + USB gaming headset / separate `eCommunications` chat device) capture both game and voice audio simultaneously, plus dynamic launcher→game PID handoff tracking (`AppTargetSpec` + `match_spawned_game_pid`) that follows spawned game subprocesses (e.g. `VALORANT.exe -> Shipping`) without leaking unrelated system audio in `TargetAppOnly` mode.
  - Expanded silence-aware & drift-adaptive `SourceFifo` (`32 ms` jitter cushion, `200 ms` ceiling, `push_loopback_anchored` idle-silence→gunshot attack preservation, smooth `1.0018x` / `0.9992x` fractional resampling with `128`-frame cross-fade guard) to absorb fast USB microphone crystal skew without clicks or overflow.
  - Added pre-allocated `AudioPacketPool` recycling (`16` initial / `32` max `4 KB` PCM16 buffers) eliminating hot-path audio allocations.
- **Priority Dual-Channel Encoder, Universal GPU Optimization & `AdaptivePacer` (`main.rs`, `gpu.rs`, `wgc.rs`, `mp4.rs`):**
  - Upgraded `EncoderHandle` to separate priority `audio_rx` + bounded `video_rx` channels with `Condvar` waking: every pending audio block is drained and recycled *before* encoding each video frame, guaranteeing heavy 4K/180FPS encoding never starves AAC packets.
  - Increased D3D11 `RingPool` from `16` to `24` surfaces, removed redundant per-frame `ctx.Flush()` stalls in `gpu.rs` and `wgc.rs`, reduced DXGI `DuplicateOutput` recovery retry from `250 ms` to `60 ms`, and added zero-copy `Wgc::open_on_existing_device` monitor hot-backup when DXGI stalls for `> 180 ms`.
  - Added `GpuVendor` detection via `IMFDXGIDeviceManager` (`NVIDIA`, `AMD AMF`, `Intel QuickSync`, `Qualcomm`) enabling low-latency single-frame MFT turnaround on AMD/Intel/Qualcomm while preserving NVENC quality (with `BPictureCount = 0` universally), and upgraded AAC-LC encoding to `256 kbps` with automatic `192 kbps` fallback.
  - Added `AdaptivePacer` staying `100%` uncapped on fast GPUs while smoothly widening capture intervals (`1.2×` EMA encode time, `30 FPS` floor) under iGPU or heavy 4K backpressure.
- **Studio Output-Device Picker & Live HUD Game-Audio Meter (`studio.rs`, `hud.rs`, `cfg.rs`):**
  - Added persistent `output_device_id` (`out_dev_id=...`) and an interactive `Hit::OutputDevPick` dropdown in Card 4 (`Otomatik: Tüm oyun & kulaklık çıkışları` with automatic `Çift Çıkış` badge on multi-output PCs, or pin any specific headset/speaker endpoint).
  - Added a live game/app audio mini-meter bar inside the floating recording HUD reading `app_peak_vu`.

## v0.9.9

### Added & Fixed
- **Universal Laptop & Battery Hardware Detection (`rustdows-common`, `topbar`, `rustdows-studio`):**
  - Added `rustdows_common::power::{BatteryStatus, battery_status}` combining `GetSystemPowerStatus` and `GetPwrCapabilities` (`LidPresent`, `SystemBatteriesPresent`, `BatteriesAreShortTerm`) to accurately distinguish **Desktop PCs** (no battery), **Desktop UPS units** (short-term backup power — never misreported as a laptop battery), and **Laptops** (on battery, plugged in, actively charging, remaining runtime, Battery Saver, removable-battery-pulled chassis, and atomic `LAST_PCT` stabilization against momentary `255` wake-from-sleep readings).
- **Laptop Adaptations & UI Polish in `Rustdows Studio` (`plugins/rustdows-studio`):**
  - **Responsive HiDPI Laptop Auto-Fit Scaling (`studio.rs`):** Added `effective_layout_dpi` at startup and on `WM_DPICHANGED` so compact and high-DPI laptop displays (`1366×768 @ 125%`, `1920×1080 @ 150% / 175%`) scale the entire `920 × 640` Studio layout proportionally without ever clipping the bottom `"● Kaydı Başlat"` transport bar.
  - **Precision Touchpad Smooth Scrolling (`studio.rs`):** Added `WHEEL_DELTA` (`120`) micro-delta accumulation (`accumulate_wheel_steps`) with instant direction-reversal reset so laptop two-finger precision touchpad scrolling glides smoothly across `Kliplerim` and volume faders instead of jumping `8×` per gesture.
  - **Smart Laptop Battery Eco Guard & Critical Auto-Save (`cfg.rs`, `main.rs`, `hud.rs`, `studio.rs`, `widgets.rs`):**
    - Added `battery_eco` (`Laptop Pil & Akıllı Eko Koruması`, default `true`) and `StudioPreset::LaptopEco` (`💻 Laptop / Pil Tasarrufu · 60 FPS · Akıllı Eko`): automatically steps `120 FPS` / `Unlimited` down to `60 FPS` (`0.75–0.85×` VBR) when a laptop runs unplugged on battery / Battery Saver, while staying `100%` uncapped on AC power and on all Desktops.
    - Added `<= 5%` critical-battery graceful stop & `.mp4` / `.mic.wav` auto-finalization before sudden laptop power loss, plus a live `🪫 XX%` low-battery (`<= 20%`) alert pill in the floating recording HUD.
    - Added an adaptive Liquid Glass vector battery & Eco capsule in the Studio header on laptops (completely hidden on desktops), live hardware power diagnostics in `Gelişmiş`, and dual-tone specular glass card & pill highlights.
- **Oxid Dock & Control Center Battery UI Polish (`plugins/topbar`):**
  - Wired `refresh_status` to `rustdows_common::power::battery_status()`, added a crisp anti-aliased vector charging lightning bolt on the Oxid dock battery icon when plugged in, proportional Segoe Fluent battery decile/charging/saver glyphs + remaining `h:mm` runtime in the Quick Settings / Control Center battery capsule, and full Turkish (`tr:`) localized tooltips (`Pil %XX · Şarj oluyor / Prize takılı / ~X sa Y dk kaldı`).

## v0.9.8

### Added & Fixed
- **Universal Multi-Hardware & Multi-Vendor Compatibility for `Rustdows Studio` (`plugins/rustdows-studio`):**
  - **Hybrid Gaming Laptop & Older DirectX 10/11 GPU Support (`gpu.rs`, `wgc.rs`):** Added `adapter_for_rect` so dual-GPU Optimus / AMD+NVIDIA laptops always bind D3D11 and `Windows.Graphics.Capture` to the specific adapter driving the target display (keeping `DxgiMonitorDup` scanout fallback working across iGPU+dGPU topologies), added `D3D_FEATURE_LEVEL_11_1 -> 11_0 -> 10_1 -> 10_0` negotiation, and added automatic fallback when older WDDM drivers refuse `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`.
  - **Vendor-Agnostic Encoder Ladder & Playback-Safe HEVC Check (`mp4.rs`):**
    - Negotiates `PeakConstrainedVBR (3)` → `UnconstrainedVBR (2)` → `CBR (0)` via `ICodecAPI` across **AMD AMF, Intel QuickSync, NVIDIA, and Qualcomm** hardware MFTs.
    - Expanded rate negotiation (`encoder_rate_ladder`: `requested -> 240 -> 180 -> 144 -> 120 -> 60 -> 30`) so 4K high-refresh monitors on integrated / older GPUs step down to `4K60` / `4K30` hardware encoding instead of failing, plus automatic **CPU Software H.264 MFT fallback** (`<= 60 FPS`, `<= 28 Mbps`) on VMs / systems without hardware video encoders.
    - `VideoCodec::AutoHevc` now verifies via `MFTEnumEx` (`system_has_hevc_decoder`) that Windows has an HEVC decoder installed before picking HEVC, falling back automatically to Hardware H.264 High Level 5.2 on stock Windows PCs without HEVC Video Extensions so every recorded clip plays natively everywhere.
  - **Zero-Snowball Native VFR Pacing on Low/Mid-Range GPUs (`main.rs`):** Removed duplicate texture re-encoding after dropped frames so integrated and mid-range GPUs self-pace cleanly at variable frame rates under heavy game load without encoder queue snowballing while audio remains locked to the master clock.

## v0.9.7

### Fixed
- **Overhauled `Rustdows Studio` Audio Recording Engine — Zero Chopping, Exact A/V Sync, Universal Device Compatibility (`plugins/rustdows-studio`):**
  - **Master-Clock Dual-FIFO Audio Synchronizer (`audio.rs`, `main.rs`):** Fixed the critical dual-stream desynchronization bug where pumping independent `10 ms` WASAPI `app` loopback and `mic` capture streams on a `180 Hz` capture loop (`frames = max(app, mic)`) chopped both streams at 50–65 Hz and stretched audio duration by up to `1.73×` (verified on real `180 FPS` clips: `8.59 s` video vs `14.89 s` audio with `560` chop transitions → now `0` chop transitions and `< 0.02 s` A/V delta). Both sources now buffer in independent `20 ms`-cushioned stereo FIFOs driven strictly by the master recording clock, with `0.67 ms` (`32`-frame) cosine micro-fades across WASAPI loopback idle intervals and smooth `64`-frame cross-fade drift trimming for multi-hour sessions.
  - **Contiguous `1024`-Frame AAC-LC Blocks & Exact Final Stop Flush (`audio.rs`, `mp4.rs`, `main.rs`):** Eliminated erratic sub-frame micro-packets and `100 ns` integer-division timestamp gaps (`audio_sample_span` guarantees `t0(k+1) == t0(k) + dur(k)` across every `1024`-frame AAC block); pre-warmed WASAPI streams *before* grabbing video frame `0`, and flushed the remaining `20 ms` cushion to the exact end timestamp of the final video frame on Stop (keeping `.mp4` and `.mic.wav` stems sample-aligned).
  - **Universal WASAPI Channel/Format Adapter & Hot-Swap Resilience (`audio.rs`):** Added automatic fallback to native `GetMixFormat()` channel counts (`1 ch` mono USB/XLR microphones centered to stereo `[m, m]`, `5.1`/`7.1` virtual-surround gaming headsets ITU-R BS.775 downmixed preserving center dialogue & rear channels, `Int16`/`Int24`/`Int32`/`Float32`, `44.1–192 kHz` linear resampler), `NaN`/`Inf` sample sanitization, a `20 Hz` 1-pole DC-blocking high-pass filter on microphone input, a `160 ms` voice-hold + dual-threshold hysteresis noise gate (eliminating syllable chatter), and automatic `1.5 s` default playback/microphone endpoint hot-swap tracking.
  - **Process-Tree Root Audio Isolation & Safe Full-Monitor Defaults (`audio.rs`, `cfg.rs`, `studio.rs`):** Added `resolve_audio_tree_pid` (`ToolHelp` parent walk within the same app family so multi-process games like `VALORANT.exe -> Shipping` and Chromium/Electron/Discord `AudioService` subprocesses are captured completely), pre-selected fullscreen games in `Window` mode, and fixed `Auto` in `Full Monitor` / `GamingUnlimited` mode to record Full System audio instead of accidentally isolating a silent background IDE window.

## v0.9.6

### Added & Fixed
- **Truly Asynchronous Oxid Start Menu + Soft Native-VSync Animations & Breathing Caret (`topbar`):**
  - **100% Non-Blocking Async Liquid Glass (`liquid.rs`, `fly.rs`):** Oxid panels (`Mat::Panel`) no longer block the UI thread waiting on `rust-glass` GPU readback (`recv_timeout(400 ms)`). Frame 0 renders immediately in `< 0.5 ms` using a 2-pass separable frosted-glass CPU preview from the screen backdrop while the full refractive `rust-glass` shader runs asynchronously on the GPU worker thread and seamlessly cross-fades in via `WM_APP_GLASS_READY` (`fade_frame`, `140 ms`).
  - **Zero-Repaint 180 Hz Spring Open & Close (`fly.rs`, `liquid.rs`):** Enabled damped-harmonic spring open (`stiffness=460, damping=36`) and close (`stiffness=580, damping=44`, reversing cleanly from live `panel_alpha` if closed mid-open) for Oxid glass panels via `UpdateLayeredWindow` `SourceConstantAlpha` + vertical glide (`set_slide_transform`) — zero pixel repainting during panel motion and `0%` CPU once settled.
  - **Smooth Hover Fades, Subtle Tile Lift & Gliding Blue Selection Pill (`fly/draw/mac.rs`):** Every Oxid Start favorite tile (with subtle `2 px` upward icon lift), app row, sidebar link, search keyboard icon, and power button glides smoothly on hover via `anim::hv()`, while the blue active-row highlight glides vertically via `SpringParams::SNAPPY` on keyboard navigation (snapping cleanly on open/query/scroll).
  - **Smooth-Breathing Blue Caret & Zero-Collision Placeholder (`fly/ime.rs`, `fly/draw/{mac,pages,win7}.rs`):** Added macOS-style cosine-breathing rounded pill caret (`caret_alpha_for`: `480 ms` solid hold via sleeping timer → `200 ms` VSync fade-out → `280 ms` hidden sleep → `200 ms` VSync fade-in, snapping solid on every keystroke/click and hiding when unfocused) and shifted the search placeholder right (`+7 px` in Oxid, `+6 px` in Win11/Win7) so the caret never collides with `"Uygulamalarda ara"`.

## v0.9.5

### Fixed
- **Eliminated Oxid Start Menu lag, flaky search typing, and mis-centered opening position (`topbar`, `rustdows-common`):**
  - **Left-Corner Start Anchoring (`fly.rs`):** Added `start_anchored_left(mac, start_left, align_left)` so in Oxid style (where the Windows Start icon always sits at the far-left corner of the dock) — as well as classic `start_left` / `align_left` taskbars and secondary monitors (`place_at_bar_x`) — the Start menu opens anchored cleanly above the corner Start icon instead of jumping to the center of the screen.
  - **Zero-Stutter Batched Painting & Non-Blocking Icons (`dwrite.rs`, `fly/draw/mac.rs`, `fly/draw.rs`, `fly/appicons.rs`, `fly/start.rs`, `liquid.rs`):**
    - Added `dwrite::batch_scope(dc, clip)` so all ~55 Start menu text & glyph strings render in **1** Direct2D `BindDC/BeginDraw/EndDraw` pass instead of ~47–56 separate GDI↔D2D flushes per frame.
    - Replaced synchronous `lnk_icon_at` disk/COM icon loads inside `mac_start` `WM_PAINT` with non-blocking `cached_icon()` + priority favorites pre-warming in `enqueue_missing_icons()`.
    - Cached all 3 previously per-frame `CreateFontW/DeleteObject` Start fonts in `cached_fly_fonts`, added O(1) `VIEW_CACHE` inside `filtered()`, coalesced `WM_MOUSEMOVE` hover repaints to native display VSync (`vsync::Slot::FlyPaint`), and enabled half-res (`f = 2`) Liquid Glass panel blur across all DPIs (`4×` faster Start opening on 1080p 100% DPI).
  - **Synchronized Search Focus & Zero Dropped First Keystrokes (`fly.rs`, `run.rs`, `fg.rs`, `mac.rs`):**
    - Moved `force_fg(hw)` + `SetFocus(hw)` *before* synchronous `RedrawWindow` on Start open, strengthened `fg::force` with `AllowSetForegroundWindow(ASFW_ANY)` + `SetActiveWindow` + `SetFocus`, added non-closing initial focus reclaim (`RECLAIM_CLOSE_ON_FAIL`), click-to-focus in `WM_LBUTTONDOWN` + `WM_MOUSEACTIVATE` + `WM_ACTIVATE`, and synced `VK_DELETE` / `WM_APP_APPS` / Oxid Search pill (`fly::typed()` + Turkish `"Ara"`).
    - Fixed `kb_hook` races in `run.rs`: guarded `note_typing_dismiss()` with `!fly::start_open_atomic()` and added an `80 ms` synthetic Win-release grace window (`should_swallow_stuck_win`) so rapid typing right after pressing `Win` never gets swallowed.

## v0.9.4

### Fixed
- **Eliminated in-game stuttering, freezes, black startup frames, stretched-resolution dropouts, and A/V desync in `Rustdows Studio`:**
  - **2-Thread Async Capture-to-Encoder Pipeline (`main.rs`, `mp4.rs`):** Decoupled WGC/DXGI frame capture + WASAPI audio (`THREAD_PRIORITY_ABOVE_NORMAL`) from `IMFSinkWriter` NVENC/NVMe writes via a lock-free bounded video gate (`MAX_VIDEO_IN_FLIGHT = 6`) paired with an unbounded audio channel (`0` dropped audio, O(1) excess-video drop under transient stalls, negotiated encoder FPS feedback).
  - **Real-Time NVENC Tuning & `16`-Slot GPU `RingPool` (`gpu.rs`, `mp4.rs`, `plan.rs`, `cfg.rs`):** Raised `RING_LEN` from `6` → `16` so capture never overwrites a texture NVENC is still reading; set `MF_SINK_WRITER_DISABLE_THROTTLING = 1`, `CODECAPI_AVEncMPVDefaultBPictureCount = 0`, `CODECAPI_AVEncCommonQualityVsSpeed = 50` (NVENC real-time P4 HQ, `~2.1 ms/frame` at `1080p180` on RTX 3060 Ti), and `1.35×` peak VBR capped at `150 Mbps`; changed `FpsChoice::Unlimited::nominal_fps(monitor_hz)` to `monitor_hz.max(60)` (eliminates artificial `240 FPS` / `165 Mbps` saturation on `180 Hz` displays while preserving zero fixed upper cap for `240/360/540 Hz` displays and eliminating `%100` CPU `wait = 0` busy-spin).
  - **WGC Frame Lifecycle & Exclusive Fullscreen / Stretched-Res Shield (`wgc.rs`, `gpu.rs`, `main.rs`):** Fixed premature `Direct3D11CaptureFrame` drop in `Wgc::drain_latest()`, raised WGC frame pool to `4` slots with explicit `.Close()`, added automatic in-session `DxgiMonitorDup` fallback when a foreground non-iconic game stalls WGC for `>= 1.2 s`, prioritized DXGI Desktop Duplication first in `Full monitor` mode, and removed rigid monitor-size rejection in `Gpu::update()` so stretched resolutions (`1280×960`, `1440×1080`) scale smoothly via `VideoBlitter`.
  - **Zero-Pre-Roll Audio Sync (`audio.rs`, `main.rs`):** Opened `AudioEngine` after video pipeline startup and called `flush_preroll()` at `t = 0.00s`, cutting A/V desync from `1.05–2.10 s` down to `~0.005 s`.
  - **0.0% CPU When Minimized (`studio.rs`):** Handled `WM_SIZE (SIZE_MINIMIZED / SIZE_RESTORED)` and `IsIconic` guards across `VU_TIMER` (`66 ms` / `15 Hz`), `vsync`, `WM_PAINT`, `PreviewWorker`, `STUDIO_CLIP_DONE_MSG`, and `probe_vu_tick`, eliminating the background CPU burn while minimized during gameplay.

## v0.9.3

### Added
- **Redesigned `Rustdows Studio` (`920 × 640` Apple/Oxid Liquid Glass UI):**
  - 3-tab widescreen layout (`Stüdyo`, `Kliplerim`, `Gelişmiş`) powered by uncapped `rustdows_common::vsync` spring animations (sliding segmented controls, iOS/macOS toggle switches, specular glass card borders, zero fixed-Hz UI cap).
  - **True Unlimited FPS (Uncapped VFR) recording:** Replaced the old `MonitorNative` (`180 Hz` / `240 Hz` clamped) choice with `FpsChoice::Unlimited` (`Sınırsız FPS`) using zero-throttle high-res timer polling, monotonic VFR timestamps (`>= 1.0 ms` step), automatic nominal MFT header rate negotiation (`[monitor_hz.max(240), 240, 120]`), and live measured FPS readout in both the floating HUD and Studio transport bar.
  - **Live `16:9` Stage Preview & Real App Icons:** Background `Condvar`-parked `4 Hz` preview (`0.0%` CPU when hidden, minimized, on another tab, or recording) with `PrintWindow(PW_RENDERFULLCONTENT)` support, `Alt+Tab` shield badge for minimized games, and cached `HICON` icons inside source/audio dropdowns.
  - **Built-in Clips Library (`Kliplerim`):** Fast single-frame Media Foundation thumbnails (`160×90`) and duration/codec/resolution chips, 1-click **Discord `CF_HDROP` clipboard copy** (`Ctrl+V` ready), inline Unicode rename (syncing companion `.mic.wav`), Play, Reveal in Folder, and Windows Recycle Bin delete (`SHFileOperationW`).
  - **Pro Audio Mixer & Workflow Controls:** Calibrated `-48..0 dB` multi-zone VU meters with `800 ms` peak-hold & `CLIP` latch, 1-click app/mic mute toggles, mouse-wheel `±5%` fine adjustment, right-click/double-click `100%` reset, 1-click Quick Presets (`Oyun · Sınırsız FPS`, `Masaüstü / Rehber`, `Discord Klip`), `auto_copy_clipboard`, `keep_studio_on_record` (minimize instead of closing), storage capacity estimator bar, and keyboard shortcut guide.

## v0.9.2

### Added
- **Standalone `Rustdows Studio` desktop application (`rustdows-studio`, `topbar`, `rustdows`):**
  - Split the screen recorder out of `topbar.exe` into its own standalone executable (`C:\Program Files\rustdows-studio\rustdows-studio.exe`) with a bespoke multi-size Liquid Glass camera icon (`16–256 px`), Start Menu shortcut, Desktop shortcut, and Oxid Dock pin.
  - Proper Windows application window (`WS_EX_APPWINDOW`, `WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU`, `WM_NCCALCSIZE` borderless chrome, Minimize button, and `WM_SETICON`) so `Rustdows Studio` appears normally in **Alt+Tab**, **Win+Tab**, and the taskbar/dock without floating over fullscreen games.
  - Standalone virtual-screen region selector overlay (`region.rs`), persistent config in `%APPDATA%\Rustdows\recorder.txt`, and `topbar` slimmed to a pure lightweight launcher + IPC client (`rec/ipc.rs` with `IsIconic` restore and `RustdowsRecHost` watchdog).

### Fixed
- **Eliminated `160 × 160` pixelated recordings when capturing Alt+Tabbed / fullscreen games (`rustdows-studio`):**
  - **Root cause:** Opening Studio or Alt+Tabbing out of fullscreen games (`VALORANT`, etc.) minimized the game window (`IsIconic`, `160 × 28`), which caused `Wgc::open` to clamp the encoder canvas to `160 × 160` for the entire recording and caused `list_audio_target_apps()` to hide minimized games.
  - **Fix:** Added `resolve_window_canvas()` so minimized/zoomed/borderless windows always lock the encoder canvas to the host monitor's full native resolution (`1920 × 1080`, `2560 × 1440`, `3840 × 2160`); kept `IsIconic` windows selectable in the window & audio dropdowns (`[Alt-Tab]` badge); protected `Wgc::drain_latest()` from shrinking the frame pool or overwriting `self.last` with `160 × 28` stubs during mid-recording Alt+Tab; defaulted new configs to `Monitor` mode for instant Alt+Tab reliability.
  - **Quality tuning:** Removed `MF_LOW_LATENCY = 1` from `mp4.rs`, added HEVC Main profile + `ICodecAPI` tuning (`LowLatency = false`, `QualityVsSpeed = 85`, 2s GOP, `PeakConstrainedVBR` with `1.5×` burst headroom), and raised `ScreenIdentical` base bitrate (`75 Mbps` H.264 / `67.5 Mbps` HEVC @ 1080p60, `~107–119 Mbps` @ 1080p120).

## v0.9.1

### Fixed
- **Eliminated `topbar.exe` crash & taskbar flicker ("gitgel") when opening/using Rustdows Recorder Studio (`topbar`):**
  - **Root cause (`0xc0000409` / `FAST_FAIL_FATAL_APP_EXIT`):** Refactored `rec/studio.rs` `WM_LBUTTONDOWN` into a 2-phase borrow-free dispatch (`prepare_click_action` → drop `RefCell` borrow → execute modal Win32 loops `TrackPopupMenu` / `IFileOpenDialog::Show` / `SetCapture` / `SetWindowDisplayAffinity` / `ShellExecuteW` → `apply_picker_result`) with `MODAL_OPEN` re-entrancy guard and defensive `try_borrow`/`try_borrow_mut` across all `studio_proc` and `hud.rs` `pill_proc` handlers.
  - **Out-of-process Screen Recorder isolation (`topbar.exe --recorder-host` & `--recorder-region`):** Moved the entire Recorder Studio UI, `Windows.Graphics.Capture`, `D3D11`, `Media Foundation`, and `WASAPI` capture pipeline out of the `topbar.exe` taskbar shell into a dedicated child process (`rec/ipc.rs`). Even if an external GPU driver or audio endpoint faults, `topbar.exe` stays 100% alive with zero dock flicker, while lock-free `REMOTE_RUNNING` state sync, `Win+Shift+R` stop, `Ctrl+Shift+M` live mic mute, and `WM_COPYDATA` recording-saved notifications work seamlessly across UIPI.
  - **Audio probe & GDI polish:** Replaced UI-blocking `probe_thread.join()` with generation-stamped (`probe_gen: AtomicU64`) non-blocking VU probes, added bounded probe handoff before recording starts so WASAPI loopback/mic handles never contend, added `WM_CAPTURECHANGED` slider cleanup, cached Studio `HFONT`s + persistent offscreen `BackBuf` with dirty-checked `VU_TIMER` repaints, and paired `CoInitializeEx` with RAII `ComGuard`.

## v0.9.0

### Added
- **Rustdows Recorder Studio (`topbar`, `rustdows-common`):**
  - Dedicated pure-Rust Screen Recorder Studio window (`Win+Shift+R`, Start Menu `"Ekran Kaydedici"`, Quick Settings footer Recorder button, `Win+Shift+S` Video `"Stüdyo"`, and `topbar.exe --recorder`).
  - **Capture Sources:** Isolated application/game window or full monitor via `Windows.Graphics.Capture` (with border-hide and cursor toggles plus resize-safe `ID3D11VideoProcessor` blitting), and custom region capture via zero-copy DXGI Desktop Duplication backed by a pre-allocated **6-surface D3D11 ring pool**.
  - **High-FPS & Screen-Identical Quality:** `30 / 60 / 120 / Monitor Native Hz` high-resolution waitable timer pacing (`CreateWaitableTimerExW`), dynamic bitrate scaling (`Screen-identical` / `High` / `Balanced`), `BT.709` color signaling, `MF_MT_MINIMUM_DISPLAY_APERTURE` exact cropping, and automatic hardware **HEVC (H.265)** MFT encoding with **H.264 High Level 5.2** fallback — zero NVIDIA GeForce Experience / ShadowPlay dependency, 100% anti-cheat / Vanguard safe.
  - **Per-Application Audio Isolation & Optional Microphone:** `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK)` isolates only the selected app's audio (and child subprocesses), alongside full-system loopback or muted modes. Microphone capture is strictly opt-in (never opens an `eCapture` device while off) and includes device selection, independent `0–150%` app / `0–200%` mic gain sliders, live VU meters, smooth noise gate (`Off` / `Low` / `Medium`), soft-clip Float32 mixer, `Ctrl+Shift+M` live mic mute, and optional separate `.mic.wav` stem recording.
  - **Floating HUD & Extras:** Draggable recording capsule with live timer, FPS readout, Pause/Resume, Mic Mute, and Stop; optional `3s`/`5s` countdown, hook-free mouse click-highlight ring, `WDA_EXCLUDEFROMCAPTURE` hiding, and persistent output folder / settings in `%APPDATA%\Rustdows\recorder.txt`.

### Fixed
- **Oxid Start Menu Overhaul (`topbar`, `rustdows-common`, `rustdows`):**
  - Completed missing Turkish (`tr:`) localization across Start search, section headers, badges, power labels, tooltips, and menus (`"Uygulamalarda ara"`, `"Sabitlenenler"`, `"Son kullanılanlar"`, `"Tüm uygulamalar"`, `"Yeni"`, `"Ekran Kaydedici"`, etc.).
  - Added Turkish-aware search folding (`tr_fold`: `İ/I/ı/i -> i`, `ğ/ü/ş/ö/ç`) in `common/src/apps.rs` and `fly/start.rs`.
  - Fixed Oxid Start's 12 px vertical jump on open (misaligning Liquid Glass backdrop refraction) and removed the 160 ms hover freeze.
  - Fixed `favorites()` cache key to invalidate instantly on `PINNED_GEN` / `APPS_GEN` / `RECENT_GEN` changes; filtered stale legacy `WinRust {Disk,Settings,Shortcuts,Updater}.lnk` (and added automatic cleanup in `src/update/mod.rs`); deduplicated shortcuts pointing at the same `.exe` target; filtered helper/updater/manager companions from auto-populated Most-Used tiles.
  - Switched Start icon loading to high-resolution `PrivateExtractIconsW` / `.lnk` `GetIconLocation` + `icon_hq::draw_scaled` Lanczos-2 rendering, wrapped Favorites labels cleanly onto 2 lines, added a draggable 4 px rounded scrollbar, and routed Start's right-column tools directly to `rust-explorer`, `rtaskmgr-win32`, `rust-settings` (Shift for Windows Settings), and `Rustdows Recorder Studio`.

## v0.8.15

### Fixed
- **Restored clean centered floating Oxid Liquid Glass dock (`topbar`):**
  - Reverted full-width Oxid bar back to the balanced, centered floating rounded Liquid Glass capsule dock (`fill=false`, always visible above/below maximized windows without colliding with bottom app inputs).
- **Fixed desktop wallpaper randomly reverting/flashing back and forth (`rustdows-common`, `rust-explorer`, `rust-settings`):**
  - `wallpaper::pick_newest_source()` now strictly trusts an explicit valid `Control Panel\Desktop\WallPaper` file instead of overriding it with an older/frozen `TranscodedWallpaper` whose mtime looked newer than user-chosen photos under `rs-shell`.
  - Switched BMP wallpaper caching to atomic byte writes (fresh mtime), routed `rust-settings` `pick_wallpaper` and `rust-explorer` "Set as desktop background" through `wallpaper::set()`, eliminated redundant `bmp(true)` double-writes in `follow_wallpaper()`, and invalidated `rs-desktop`'s child `WorkerW` on wallpaper updates so no stale background strip remains.

## v0.8.14

### Added
- **Full-width edge-to-edge Oxid Liquid Glass taskbar (`topbar`, `rustdows-common`):**
  - Default Oxid mode (`fill=false`) now renders a **100% monitor-width, edge-to-edge Liquid Glass bar** (`dock_gap = 0`, `radius = 0`) with centered Start, Search, Task View, and App icons (respecting `align_left` and clamping cleanly before the right tray group) and full right-edge Show Desktop support.
  - Maximized windows sit flush right above the bar with **zero side gaps, zero bottom gap, and zero overlap** with bottom app inputs (Discord, WhatsApp, editors), while keeping the bar always visible during normal work (and still auto-hiding for fullscreen games/videos).
  - Clamped `liquid.rs` backdrop sampling to monitor bounds so full-width glass has zero dark vignette along screen edges.
  - Enabling `fill=true` in Oxid settings remains available for users who prefer the floating pill dock.

### Fixed
- **Prevent upstream `WinRust-update` hijacking (`rustdows`):**
  - `src/update/mod.rs` now automatically stops and removes any legacy `WinRust-update` scheduled task so upstream `HuhDept/WinRust` releases can never silently overwrite installed `Rustdows` binaries.

## v0.8.13

### Improved
- **macOS-grade intent-reveal & instant-dismiss for Oxid dock (`topbar`):**
  - Replaced instant bottom-edge pop-up with a unified `DockRevealGate` state machine (`anim.rs`, `fullscreen.rs`, `run.rs`): hidden dock now requires a deliberate **`220 ms`** dwell inside a narrow **`300 px` × `2 px`** bottom-center band (suppressed during mouse drags/selections), preventing accidental pop-ups when clicking bottom chat inputs (Discord, WhatsApp, editors).
  - Tightened visible keep-open hitbox to the actual dock body (`+4 px` vertical margin) instead of including invisible upward magnification headroom, only keeping headroom active when hovering a magnified icon (`mac::headroom_hit`), and reduced leave hide delay over covered apps from `320 ms` to **`180 ms`**.
  - Added **0 ms instant dismiss** when typing in an app (`650 ms` cooldown) or clicking outside the dock body (`450 ms` cooldown) while keeping Start menu / tray flyouts / Task View protected.

## v0.8.12

### Added
- **Apple macOS-style zero-gap full-screen & soft bottom-center Oxid dock reveal (`topbar`, `rustdows-common`):**
  - Default Oxid glass layout now uses full-screen workarea (`fill=true, float=false, shelf=false`) so maximized windows occupy 100% of the monitor with zero bottom gap and zero notch.
  - Added bottom-center hover trigger (`dock_pointer_over`) so the hidden dock reveals softly only when the cursor reaches the bottom-center band (ignoring bottom-left and bottom-right corners).
  - Upgraded Oxid dock slide-in/out to atomic hardware DWM `UpdateLayeredWindow` position + smooth global opacity ramp (`DOCK_SHOW_MS=280ms` quartic ease-out, `DOCK_HIDE_MS=220ms`, `10ms` edge polling) with zero repaint jitter.
  - Improved `mac::app_under` to detect maximized `RustExplorer` windows, asymmetric maximized window frames, and normal overlapping windows cleanly across monitors.

### Fixed
- **Small `.exe` icon grey square frame ("çentik") (`topbar`):**
  - Extracted native embedded `.exe` icons directly via `PrivateExtractIconsW` ahead of `IShellItemImageFactory`, eliminating Windows Explorer's Jumbo hollow grey square border around small legacy app icons (such as `goodbyedpi.exe`).
  - Added defense-in-depth `has_shell_jumbo_frame()` rejection for shell-returned icons while keeping solid square app logos intact.
- **`Win+Tab` Task View focus stability (`topbar`):**
  - Added `SetFocus(hw)` on open and a `220 ms` transient `WM_KILLFOCUS` guard (plus `BAR` focus tolerance) so `Win+Tab` Task View stays open reliably without bouncing closed on activation.
- **Oxid settings live sync & layer hygiene (`oxid-settings`, `topbar`):**
  - `oxid-settings` now broadcasts `style::broadcast()` on every `glass.txt` change (`fill`, `float`, `shelf`, `dock`, `icon`, `round`, `tint`, `clarity`, `liquid`, `search`, `taskview`, `bell`).
  - `fullscreen::keep_in_place` now validates non-vertical bar height (`bar_h() + mac::headroom()`) and `placement::apply_chrome` resets `liquid::tilt` when leaving Oxid or disabling the notch shelf.

## v0.8.11

### Fixed
- **Taskbar style/position shift & UIPI delivery (`topbar`):**
  - Allowed `style::msg()` (`RustdowsStyleChanged`) through UIPI via `ChangeWindowMessageFilterEx` so non-elevated `rust-settings` and `oxid-settings` broadcasts take effect immediately instead of being silently dropped (`ERROR_ACCESS_DENIED`).
  - Added atomic `BarChromeState` drift detection (`sync_style_if_changed()`) before `keep_in_place()` so TTL-expired style/edge/size/glass changes always trigger full `apply_style_reload()` + `relook(true)` instead of half-switching via `resize_bar_only()`.
  - Added a `paint()` surface/height sanity guard (deferred timer `45`) so `topbar` never calls `UpdateLayeredWindow` across a stale layer mode or mismatched height during `win7` / `win11` / `Oxid` transitions, and guarded `mac::width_step()` when leaving Oxid.

## v0.8.10

### Fixed
- **Personalization & taskbar settings reliability (`rust-settings`, `topbar`, `rustdows-common`):**
  - Changing **Bar size** or **Icon size** in Settings now clears fixed `icon=`/`dock=` pixel overrides in Oxid's `glass.txt`, so changes apply immediately under Oxid.
  - Added full **Bar opacity** support to Oxid's `Liquid Glass` dock (scaling only the background while keeping icons opaque) and preserved hardware **DWM Acrylic** on Windows 11 Dark/Light at all opacities.
  - Fixed hybrid glass/GDI corruption when **Oxid** is placed on **Top / Left / Right** edges (`mac_glass_mode()`).
  - Replaced dual `WS_EX_LAYERED` toggling with single-pass `apply_chrome()` transitions, ensured `topbar-corner` hides when leaving Oxid, canceled stale `BAR_SLIDE` animations on edge/size changes, and called `fs_update()` immediately so auto-hide updates without lag.
  - Secondary monitor bars (`second.rs`) now share `apply_chrome()` for consistent Acrylic/opacity state.
  - Upgraded shared file ACL grants from write-only `(W)` to modify `(M)` (`shared.rs`) so non-elevated atomic `ReplaceFileW` writes succeed cleanly, and ensured newly created `side.txt`/`autohide.txt` receive ACLs immediately.
  - Clarified `Window icons` vs taskbar icons, added Turkish/Traditional Chinese labels, added `Oxid settings…` shortcut under Oxid, annotated style-managed alignment rows (`Oxid` / `Win7`), fixed stuck dropdown hover highlight, and refreshed Personalization rows synchronously on style changes.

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
