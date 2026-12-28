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
    MonitorNative,
}

impl FpsChoice {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Fps30 => "30",
            Self::Fps60 => "60",
            Self::Fps120 => "120",
            Self::MonitorNative => "native",
        }
    }
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "30" => Self::Fps30,
            "120" => Self::Fps120,
            "native" | "hz" | "monitor" => Self::MonitorNative,
            _ => Self::Fps60,
        }
    }
    pub(crate) fn resolve(self, monitor_hz: u32) -> u32 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 => 60,
            Self::Fps120 => 120,
            Self::MonitorNative => monitor_hz.clamp(30, 240),
        }
    }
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
            app_audio: AppAudioMode::TargetAppOnly,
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

    pub(crate) fn serialize(&self) -> String {
        let b = |v: bool| if v { "1" } else { "0" };
        format!(
            "mode={}\nmonitor={}\nfps={}\nquality={}\ncodec={}\napp_audio={}\napp_vol={}\nmic_on={}\nmic_id={}\nmic_vol={}\nnoise_gate={}\nseparate_wav={}\ncursor={}\nclick_ring={}\nhide_border={}\nhide_hud={}\ncountdown={}\noutput_dir={}\n",
            self.mode.as_str(),
            self.monitor_idx,
            self.fps.as_str(),
            self.quality.as_str(),
            self.codec.as_str(),
            self.app_audio.as_str(),
            self.app_volume_pct.min(150),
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
                "app_vol" => c.app_volume_pct = v.parse::<u32>().unwrap_or(100).min(150),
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
            fps: FpsChoice::MonitorNative,
            quality: QualityPreset::High,
            codec: VideoCodec::H264,
            app_audio: AppAudioMode::TargetAppOnly,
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
            output_dir: PathBuf::from(r"D:\Clips"),
        };
        let parsed = RecorderConfig::parse(&cfg.serialize());
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn default_mode_is_monitor_for_alt_tab_reliability() {
        assert_eq!(RecorderConfig::default().mode, CaptureMode::Monitor);
        assert_eq!(CaptureMode::parse("unknown"), CaptureMode::Monitor);
    }

    #[test]
    fn config_clamps_volumes_and_resolves_fps() {
        let parsed = RecorderConfig::parse("app_vol=999\nmic_vol=500\nfps=native\n");
        assert_eq!(parsed.app_volume_pct, 150);
        assert_eq!(parsed.mic_volume_pct, 200);
        assert_eq!(parsed.fps.resolve(180), 180);
        assert_eq!(FpsChoice::Fps120.resolve(180), 120);
        assert_eq!(FpsChoice::Fps60.resolve(180), 60);
        assert_eq!(FpsChoice::Fps30.resolve(180), 30);
    }
}
