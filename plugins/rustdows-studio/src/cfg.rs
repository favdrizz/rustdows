//! Persistent configuration, monitor enumeration, and option enums for Rustdows Studio.

use super::plan::Rt;
use std::path::PathBuf;
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR,
        MONITORINFOEXW,
    },
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CaptureMode {
    Window,
    Monitor,
    Region,
}

impl CaptureMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Monitor => "monitor",
            Self::Region => "region",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "window" => Self::Window,
            "region" => Self::Region,
            _ => Self::Monitor,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FpsChoice {
    Fps30,
    Fps60,
    Fps120,
    Unlimited,
}

impl FpsChoice {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Fps30 => "30",
            Self::Fps60 => "60",
            Self::Fps120 => "120",
            Self::Unlimited => "unlimited",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "30" => Self::Fps30,
            "120" => Self::Fps120,
            "unlimited" | "uncapped" | "max" | "0" | "native" | "hz" | "monitor" => Self::Unlimited,
            _ => Self::Fps60,
        }
    }
    pub(crate) fn is_unlimited(self) -> bool {
        matches!(self, Self::Unlimited)
    }
    /// Nominal stream rate passed to the encoder/bitrate estimator.
    /// `Unlimited` tracks the monitor's real hardware refresh rate (60/144/180/240/360+ Hz)
    /// without imposing any artificial upper cap or forcing a synthetic 240 FPS override.
    pub(crate) fn nominal_fps(self, monitor_hz: u32) -> u32 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 => 60,
            Self::Fps120 => 120,
            Self::Unlimited => monitor_hz.max(60),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StudioPreset {
    GamingUnlimited,
    LaptopEco,
    DesktopGuide60,
    DiscordClip,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum QualityPreset {
    ScreenIdentical,
    High,
    Balanced,
}

impl QualityPreset {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ScreenIdentical => "native",
            Self::High => "high",
            Self::Balanced => "balanced",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "high" => Self::High,
            "balanced" => Self::Balanced,
            _ => Self::ScreenIdentical,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum VideoCodec {
    AutoHevc,
    H264,
}

impl VideoCodec {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AutoHevc => "hevc",
            Self::H264 => "h264",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "h264" => Self::H264,
            _ => Self::AutoHevc,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AppAudioMode {
    TargetAppOnly,
    FullSystem,
    Muted,
}

impl AppAudioMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::TargetAppOnly => "app",
            Self::FullSystem => "system",
            Self::Muted => "muted",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" => Self::FullSystem,
            "muted" | "off" => Self::Muted,
            _ => Self::TargetAppOnly,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NoiseGate {
    Off,
    Low,
    Medium,
}

impl NoiseGate {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Self::Low,
            "medium" => Self::Medium,
            _ => Self::Off,
        }
    }
    pub(crate) fn threshold(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Low => 0.012,    // ~ -38 dBFS
            Self::Medium => 0.032, // ~ -30 dBFS
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Countdown {
    Off,
    Sec3,
    Sec5,
}

impl Countdown {
    pub(crate) fn seconds(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Sec3 => 3,
            Self::Sec5 => 5,
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim() {
            "3" => Self::Sec3,
            "5" => Self::Sec5,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecorderConfig {
    pub mode: CaptureMode,
    pub monitor_idx: usize,
    pub fps: FpsChoice,
    pub quality: QualityPreset,
    pub codec: VideoCodec,
    pub app_audio: AppAudioMode,
    pub output_device_id: String,
    pub app_volume_pct: u32,
    pub mic_enabled: bool,
    pub mic_device_id: String,
    pub mic_volume_pct: u32,
    pub noise_gate: NoiseGate,
    pub separate_mic_wav: bool,
    pub show_cursor: bool,
    pub click_highlight: bool,
    pub hide_yellow_border: bool,
    pub hide_hud_in_video: bool,
    pub countdown: Countdown,
    pub auto_copy_clipboard: bool,
    pub keep_studio_on_record: bool,
    pub battery_eco: bool,
    pub app_muted: bool,
    pub output_dir: PathBuf,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            mode: CaptureMode::Monitor,
            monitor_idx: 0,
            fps: FpsChoice::Fps60,
            quality: QualityPreset::ScreenIdentical,
            codec: VideoCodec::AutoHevc,
            app_audio: AppAudioMode::FullSystem,
            output_device_id: String::new(),
            app_volume_pct: 100,
            mic_enabled: false,
            mic_device_id: String::new(),
            mic_volume_pct: 100,
            noise_gate: NoiseGate::Off,
            separate_mic_wav: false,
            show_cursor: true,
            click_highlight: false,
            hide_yellow_border: true,
            hide_hud_in_video: true,
            countdown: Countdown::Off,
            auto_copy_clipboard: false,
            keep_studio_on_record: true,
            battery_eco: true,
            app_muted: false,
            output_dir: default_output_dir(),
        }
    }
}

pub(crate) fn default_output_dir() -> PathBuf {
    let base = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    base.join(r"Videos\Screen Recordings")
}

impl RecorderConfig {
    pub(crate) fn load() -> Self {
        let p = crate::appdata_rustdows_file("recorder.txt");
        let Ok(text) = std::fs::read_to_string(p) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub(crate) fn save(&self) {
        let p = crate::appdata_rustdows_write_path("recorder.txt");
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, self.serialize());
    }

    pub(crate) fn apply_preset(&mut self, preset: StudioPreset) {
        match preset {
            StudioPreset::GamingUnlimited => {
                self.mode = CaptureMode::Monitor;
                self.fps = FpsChoice::Unlimited;
                self.quality = QualityPreset::ScreenIdentical;
                self.codec = VideoCodec::AutoHevc;
                self.app_audio = AppAudioMode::FullSystem;
                self.app_muted = false;
                self.hide_hud_in_video = true;
                self.hide_yellow_border = true;
            }
            StudioPreset::LaptopEco => {
                self.mode = CaptureMode::Monitor;
                self.fps = FpsChoice::Fps60;
                self.quality = QualityPreset::High;
                self.codec = VideoCodec::AutoHevc;
                self.app_audio = AppAudioMode::FullSystem;
                self.app_muted = false;
                self.battery_eco = true;
                self.hide_hud_in_video = true;
                self.hide_yellow_border = true;
            }
            StudioPreset::DesktopGuide60 => {
                self.mode = CaptureMode::Monitor;
                self.fps = FpsChoice::Fps60;
                self.quality = QualityPreset::High;
                self.codec = VideoCodec::AutoHevc;
                self.app_audio = AppAudioMode::FullSystem;
                self.app_muted = false;
                self.mic_enabled = true;
                self.show_cursor = true;
                self.click_highlight = true;
            }
            StudioPreset::DiscordClip => {
                self.mode = CaptureMode::Monitor;
                self.fps = FpsChoice::Fps60;
                self.quality = QualityPreset::Balanced;
                self.codec = VideoCodec::H264;
                self.app_audio = AppAudioMode::FullSystem;
                self.app_muted = false;
                self.auto_copy_clipboard = true;
            }
        }
    }

    /// Resolves `(effective_fps, show_unlimited_badge, bitrate_scale, eco_active)` for the current power state.
    /// Desktops (`!bat.has_battery`) and plugged-in laptops (`bat.ac_online && !bat.battery_saver`) always run
    /// at 100% uncapped requested FPS and bitrate; unplugged laptops with `battery_eco` enabled step smoothly
    /// to `<= 60 FPS` and `0.78x` VBR to prevent dGPU thermal throttling and rapid battery drain.
    pub(crate) fn effective_recording_params(
        &self,
        monitor_hz: u32,
        bat: rustdows_common::power::BatteryStatus,
    ) -> (u32, bool, f64, bool) {
        let nom = self.fps.nominal_fps(monitor_hz);
        let on_eco_power = bat.has_battery && (bat.on_battery() || bat.battery_saver);
        if self.battery_eco && on_eco_power {
            let capped_fps = nom.min(60);
            let scale = if self.quality == QualityPreset::ScreenIdentical { 0.75 } else { 0.85 };
            (capped_fps, false, scale, true)
        } else {
            (nom, self.fps.is_unlimited(), 1.0, false)
        }
    }

    pub(crate) fn serialize(&self) -> String {
        let b = |v: bool| if v { "1" } else { "0" };
        format!(
            "mode={}\nmonitor={}\nfps={}\nquality={}\ncodec={}\napp_audio={}\nout_dev_id={}\napp_vol={}\napp_muted={}\nmic_on={}\nmic_id={}\nmic_vol={}\nnoise_gate={}\nseparate_wav={}\ncursor={}\nclick_ring={}\nhide_border={}\nhide_hud={}\ncountdown={}\nauto_copy={}\nkeep_studio={}\nbattery_eco={}\noutput_dir={}\n",
            self.mode.as_str(),
            self.monitor_idx,
            self.fps.as_str(),
            self.quality.as_str(),
            self.codec.as_str(),
            self.app_audio.as_str(),
            self.output_device_id.replace(['\r', '\n'], ""),
            self.app_volume_pct.min(150),
            b(self.app_muted),
            b(self.mic_enabled),
            self.mic_device_id.replace(['\r', '\n'], ""),
            self.mic_volume_pct.min(200),
            self.noise_gate.as_str(),
            b(self.separate_mic_wav),
            b(self.show_cursor),
            b(self.click_highlight),
            b(self.hide_yellow_border),
            b(self.hide_hud_in_video),
            self.countdown.seconds(),
            b(self.auto_copy_clipboard),
            b(self.keep_studio_on_record),
            b(self.battery_eco),
            self.output_dir.to_string_lossy().replace(['\r', '\n'], ""),
        )
    }

    pub(crate) fn parse(s: &str) -> Self {
        let mut c = Self::default();
        let flag = |v: &str| v == "1" || v.eq_ignore_ascii_case("true");
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "mode" => c.mode = CaptureMode::parse(v),
                "monitor" => c.monitor_idx = v.parse().unwrap_or(0),
                "fps" => c.fps = FpsChoice::parse(v),
                "quality" => c.quality = QualityPreset::parse(v),
                "codec" => c.codec = VideoCodec::parse(v),
                "app_audio" => c.app_audio = AppAudioMode::parse(v),
                "out_dev_id" => c.output_device_id = v.to_string(),
                "app_vol" => c.app_volume_pct = v.parse::<u32>().unwrap_or(100).min(150),
                "app_muted" => c.app_muted = flag(v),
                "mic_on" => c.mic_enabled = flag(v),
                "mic_id" => c.mic_device_id = v.to_string(),
                "mic_vol" => c.mic_volume_pct = v.parse::<u32>().unwrap_or(100).min(200),
                "noise_gate" => c.noise_gate = NoiseGate::parse(v),
                "separate_wav" => c.separate_mic_wav = flag(v),
                "cursor" => c.show_cursor = flag(v),
                "click_ring" => c.click_highlight = flag(v),
                "hide_border" => c.hide_yellow_border = flag(v),
                "hide_hud" => c.hide_hud_in_video = flag(v),
                "countdown" => c.countdown = Countdown::parse(v),
                "auto_copy" => c.auto_copy_clipboard = flag(v),
                "keep_studio" => c.keep_studio_on_record = flag(v),
                "battery_eco" => c.battery_eco = flag(v),
                "output_dir" if !v.is_empty() => c.output_dir = PathBuf::from(v),
                _ => {}
            }
        }
        c
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MonitorInfo {
    pub label: String,
    pub rect: Rt,
    pub hz: u32,
    pub hmon: isize,
}

pub(crate) unsafe fn list_monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(hm: HMONITOR, _dc: HDC, _rc: *mut RECT, lp: LPARAM) -> i32 {
        let out = &mut *(lp as *mut Vec<MonitorInfo>);
        let mut mi: MONITORINFOEXW = std::mem::zeroed();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hm, &mut mi.monitorInfo) != 0 {
            let r = mi.monitorInfo.rcMonitor;
            let mut dm: DEVMODEW = std::mem::zeroed();
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            let hz = if EnumDisplaySettingsW(mi.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 && dm.dmDisplayFrequency >= 24 {
                dm.dmDisplayFrequency
            } else {
                60
            };
            let idx = out.len();
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            let primary = (mi.monitorInfo.dwFlags & 1) != 0;
            let label = if primary {
                format!("{} {} ({w}×{h} @ {hz} Hz)", idx + 1, t!("Основной", "Primary", tr: "Ana Ekran", zh: "主显示器", tw: "主顯示器", uk: "Основний"))
            } else {
                format!("{} ({w}×{h} @ {hz} Hz)", idx + 1)
            };
            out.push(MonitorInfo { label, rect: (r.left, r.top, r.right, r.bottom), hz, hmon: hm as isize });
        }
        1
    }
    let mut out = Vec::new();
    EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(cb), &mut out as *mut _ as LPARAM);
    out
}

pub(crate) unsafe fn resolve_monitor_hz(monitor_idx: usize) -> u32 {
    let mons = list_monitors();
    mons.get(monitor_idx).or_else(|| mons.first()).map_or(60, |m| m.hz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_every_field() {
        let cfg = RecorderConfig {
            mode: CaptureMode::Window,
            monitor_idx: 1,
            fps: FpsChoice::Unlimited,
            quality: QualityPreset::High,
            codec: VideoCodec::H264,
            app_audio: AppAudioMode::TargetAppOnly,
            output_device_id: "{0.0.0.00000000}.{out}".into(),
            app_volume_pct: 125,
            mic_enabled: true,
            mic_device_id: "{0.0.1.00000000}.{abc}".into(),
            mic_volume_pct: 165,
            noise_gate: NoiseGate::Medium,
            separate_mic_wav: true,
            show_cursor: false,
            click_highlight: true,
            hide_yellow_border: false,
            hide_hud_in_video: false,
            countdown: Countdown::Sec3,
            auto_copy_clipboard: true,
            keep_studio_on_record: false,
            battery_eco: false,
            app_muted: true,
            output_dir: PathBuf::from(r"D:\Clips"),
        };
        let parsed = RecorderConfig::parse(&cfg.serialize());
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn laptop_battery_eco_throttles_only_on_battery_and_never_on_desktop_or_ac() {
        use rustdows_common::power::BatteryStatus;
        let mut cfg = RecorderConfig {
            fps: FpsChoice::Unlimited,
            quality: QualityPreset::ScreenIdentical,
            battery_eco: true,
            ..RecorderConfig::default()
        };
        // Desktop PC (no battery): full 180 FPS, 1.0x bitrate, eco=false
        let desktop = BatteryStatus::default();
        assert_eq!(cfg.effective_recording_params(180, desktop), (180, true, 1.0, false));

        // Gaming laptop plugged into AC wall charger: full 240 FPS, 1.0x bitrate, eco=false
        let laptop_ac = BatteryStatus {
            has_battery: true,
            is_laptop: true,
            percent: Some(85),
            ac_online: true,
            charging: true,
            battery_saver: false,
            remaining_secs: None,
        };
        assert_eq!(cfg.effective_recording_params(240, laptop_ac), (240, true, 1.0, false));

        // Gaming laptop unplugged on battery: capped cleanly to 60 FPS & 0.75x VBR, eco=true
        let laptop_bat = BatteryStatus { ac_online: false, charging: false, ..laptop_ac };
        assert_eq!(cfg.effective_recording_params(240, laptop_bat), (60, false, 0.75, true));

        // User explicitly disables battery_eco: runs full 240 FPS even on battery
        cfg.battery_eco = false;
        assert_eq!(cfg.effective_recording_params(240, laptop_bat), (240, true, 1.0, false));
    }

    #[test]
    fn config_round_trips_v093_workflow_fields() {
        let parsed = RecorderConfig::parse("auto_copy=1\nkeep_studio=0\napp_muted=1\nfps=native\n");
        assert!(parsed.auto_copy_clipboard);
        assert!(!parsed.keep_studio_on_record);
        assert!(parsed.app_muted);
        assert_eq!(parsed.fps, FpsChoice::Unlimited);
        assert!(parsed.fps.is_unlimited());
    }

    #[test]
    fn presets_preserve_output_dir_and_monitor_while_applying_profile() {
        let mut cfg = RecorderConfig {
            monitor_idx: 2,
            mic_device_id: "usb-mic".into(),
            output_dir: PathBuf::from(r"E:\Captures"),
            ..RecorderConfig::default()
        };
        cfg.apply_preset(StudioPreset::GamingUnlimited);
        assert_eq!(cfg.fps, FpsChoice::Unlimited);
        assert_eq!(cfg.quality, QualityPreset::ScreenIdentical);
        assert_eq!(cfg.codec, VideoCodec::AutoHevc);
        assert_eq!(cfg.monitor_idx, 2);
        assert_eq!(cfg.mic_device_id, "usb-mic");
        assert_eq!(cfg.output_dir, PathBuf::from(r"E:\Captures"));

        cfg.apply_preset(StudioPreset::DesktopGuide60);
        assert_eq!(cfg.fps, FpsChoice::Fps60);
        assert!(cfg.mic_enabled && cfg.click_highlight && cfg.show_cursor);

        cfg.apply_preset(StudioPreset::DiscordClip);
        assert_eq!(cfg.quality, QualityPreset::Balanced);
        assert_eq!(cfg.codec, VideoCodec::H264);
        assert!(cfg.auto_copy_clipboard);
        assert_eq!(cfg.output_dir, PathBuf::from(r"E:\Captures"));
    }

    #[test]
    fn default_mode_is_monitor_for_alt_tab_reliability() {
        assert_eq!(RecorderConfig::default().mode, CaptureMode::Monitor);
        assert_eq!(CaptureMode::parse("unknown"), CaptureMode::Monitor);
    }

    #[test]
    fn unlimited_nominal_fps_matches_real_monitor_without_artificial_240_override() {
        assert_eq!(FpsChoice::Unlimited.nominal_fps(60), 60);
        assert_eq!(FpsChoice::Unlimited.nominal_fps(144), 144);
        assert_eq!(FpsChoice::Unlimited.nominal_fps(180), 180);
        assert_eq!(FpsChoice::Unlimited.nominal_fps(240), 240);
        assert_eq!(FpsChoice::Unlimited.nominal_fps(360), 360);
        assert_eq!(FpsChoice::Unlimited.nominal_fps(540), 540);
        assert_eq!(FpsChoice::Unlimited.nominal_fps(0), 60);
    }

    #[test]
    fn config_clamps_volumes_and_resolves_unlimited_without_cap() {
        let parsed = RecorderConfig::parse("app_vol=999\nmic_vol=500\nfps=unlimited\n");
        assert_eq!(parsed.app_volume_pct, 150);
        assert_eq!(parsed.mic_volume_pct, 200);
        assert_eq!(parsed.fps.nominal_fps(180), 180);
        assert_eq!(parsed.fps.nominal_fps(360), 360);
        assert_eq!(parsed.fps.nominal_fps(540), 540);
        assert_eq!(FpsChoice::Fps120.nominal_fps(360), 120);
        assert_eq!(FpsChoice::Fps60.nominal_fps(360), 60);
        assert_eq!(FpsChoice::Fps30.nominal_fps(360), 30);
    }

    #[test]
    fn output_device_id_roundtrips_and_survives_presets() {
        let mut cfg = RecorderConfig {
            output_device_id: "{0.0.0.00000000}.{headset-123}".into(),
            ..RecorderConfig::default()
        };
        let parsed = RecorderConfig::parse(&cfg.serialize());
        assert_eq!(parsed.output_device_id, "{0.0.0.00000000}.{headset-123}");
        cfg.apply_preset(StudioPreset::GamingUnlimited);
        assert_eq!(cfg.output_device_id, "{0.0.0.00000000}.{headset-123}");
        // Older recorder.txt without out_dev_id defaults cleanly to Smart Auto (empty string).
        assert_eq!(RecorderConfig::parse("mode=monitor\n").output_device_id, "");
    }
}
