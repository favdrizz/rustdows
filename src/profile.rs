//! Pure, unit-testable OS profile selection (Windows 10 vs Windows 11) and optional Setup flags.
//! Uses only `std` so `[[test]] name = "install-profile"` runs without admin elevation.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsMode {
    Win10,
    Win11,
}

impl OsMode {
    pub const fn from_build(build: u32) -> Self {
        if build >= 22000 { Self::Win11 } else { Self::Win10 }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "win10" | "10" | "windows10" | "windows-10" => Some(Self::Win10),
            "win11" | "11" | "windows11" | "windows-11" => Some(Self::Win11),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Win10 => "win10",
            Self::Win11 => "win11",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StylePreset {
    pub style: &'static str,
    pub align_left: bool,
    pub start_left: bool,
    pub tray_all: bool,
    pub floating: bool,
    pub static_wallpaper_id: &'static str,
    pub live_wallpaper_id: &'static str,
}

pub const fn preset_for(mode: OsMode, oxid_glass: bool) -> StylePreset {
    match (mode, oxid_glass) {
        (OsMode::Win10, false) => StylePreset {
            style: "normal",
            align_left: true,
            start_left: true,
            tray_all: true,
            floating: false,
            static_wallpaper_id: "win10-hero",
            live_wallpaper_id: "orbital-constellation",
        },
        (OsMode::Win11, false) => StylePreset {
            style: "win11-dark",
            align_left: false,
            start_left: false,
            tray_all: false,
            floating: false,
            static_wallpaper_id: "win11-bloom",
            live_wallpaper_id: "aurora-borealis",
        },
        (OsMode::Win10, true) => StylePreset {
            style: "oxid",
            align_left: true,
            start_left: true,
            tray_all: true,
            floating: true,
            static_wallpaper_id: "win10-hero",
            live_wallpaper_id: "orbital-constellation",
        },
        (OsMode::Win11, true) => StylePreset {
            style: "oxid",
            align_left: false,
            start_left: false,
            tray_all: false,
            floating: true,
            static_wallpaper_id: "win11-bloom",
            live_wallpaper_id: "aurora-borealis",
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetupOptions {
    pub os_mode: OsMode,
    pub install_wallpapers: bool,
    pub enable_live_wallpaper: bool,
    pub oxid_glass: bool,
    pub replace_explorer: bool,
}

impl SetupOptions {
    pub const fn new(default_mode: OsMode) -> Self {
        Self {
            os_mode: default_mode,
            install_wallpapers: false,
            enable_live_wallpaper: false,
            oxid_glass: false,
            replace_explorer: false,
        }
    }
}

/// GUI defaults for `(install_wallpapers, enable_live_wallpaper)`.
/// Fresh PCs without Wallpaper Engine get the built-in FrameRust pack enabled by default;
/// existing installs preserve the user's choice, and running Wallpaper Engine is never overridden.
pub(crate) fn default_gui_wallpaper_opts(
    any_installed: bool,
    wp_already_installed: bool,
    live_already_active: bool,
    we_running: bool,
) -> (bool, bool) {
    if we_running {
        (any_installed && wp_already_installed, false)
    } else if !any_installed {
        (true, true)
    } else {
        (wp_already_installed, live_already_active)
    }
}

/// Adapts the generated static wallpaper resolution to the user's real monitor (supports 1080p, 1440p, 4K),
/// clamping between 1920x1080 minimum and 3840x2160 maximum while preserving aspect ratio.
pub fn target_wallpaper_size(monitor_w: u32, monitor_h: u32) -> (u32, u32) {
    if monitor_w == 0 || monitor_h == 0 {
        return (1920, 1080);
    }
    let (mut w, mut h) = (monitor_w as f64, monitor_h as f64);
    if w < 1920.0 && h < 1080.0 {
        let s = (1920.0 / w).max(1080.0 / h);
        w *= s;
        h *= s;
    }
    let max_pixels = 3840.0 * 2160.0;
    if w > 3840.0 || h > 2160.0 || (w * h) > max_pixels {
        let s = (3840.0 / w).min(2160.0 / h);
        w *= s;
        h *= s;
    }
    ((w.round() as u32).clamp(16, 3840), (h.round() as u32).clamp(16, 2160))
}

/// Strips profile and optional-feature flags (`--win10`, `--win11`, `--oxid`, `--wallpapers`,
/// `--no-wallpapers`, `--live-wallpaper`, `--replace-explorer`) while leaving all other args untouched.
/// Returns `(remaining_words, options, explicit_os_mode, any_profile_flag_seen)`.
pub fn extract_cli_flags(args: &[String], default_mode: OsMode) -> (Vec<&str>, SetupOptions, Option<OsMode>, bool) {
    let mut opts = SetupOptions::new(default_mode);
    let mut explicit_os = None;
    let mut profile_touched = false;
    let mut rest = Vec::with_capacity(args.len());

    for a in args {
        match a.as_str() {
            "--win10" => {
                opts.os_mode = OsMode::Win10;
                explicit_os = Some(OsMode::Win10);
                profile_touched = true;
            }
            "--win11" => {
                opts.os_mode = OsMode::Win11;
                explicit_os = Some(OsMode::Win11);
                profile_touched = true;
            }
            "--oxid" => {
                opts.oxid_glass = true;
                profile_touched = true;
            }
            "--wallpapers" => {
                opts.install_wallpapers = true;
            }
            "--no-wallpapers" => {
                opts.install_wallpapers = false;
                opts.enable_live_wallpaper = false;
            }
            "--live-wallpaper" => {
                opts.install_wallpapers = true;
                opts.enable_live_wallpaper = true;
            }
            "--replace-explorer" => {
                opts.replace_explorer = true;
            }
            _ => rest.push(a.as_str()),
        }
    }
    (rest, opts, explicit_os, profile_touched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_mode_maps_build_numbers_and_parses_aliases() {
        assert_eq!(OsMode::from_build(19045), OsMode::Win10);
        assert_eq!(OsMode::from_build(21999), OsMode::Win10);
        assert_eq!(OsMode::from_build(22000), OsMode::Win11);
        assert_eq!(OsMode::from_build(26300), OsMode::Win11);
        assert_eq!(OsMode::parse("win10"), Some(OsMode::Win10));
        assert_eq!(OsMode::parse("Windows-11"), Some(OsMode::Win11));
        assert_eq!(OsMode::parse("xp"), None);
    }

    #[test]
    fn preset_for_matches_all_four_combinations() {
        assert_eq!(
            preset_for(OsMode::Win10, false),
            StylePreset {
                style: "normal",
                align_left: true,
                start_left: true,
                tray_all: true,
                floating: false,
                static_wallpaper_id: "win10-hero",
                live_wallpaper_id: "orbital-constellation",
            }
        );
        assert_eq!(
            preset_for(OsMode::Win11, false),
            StylePreset {
                style: "win11-dark",
                align_left: false,
                start_left: false,
                tray_all: false,
                floating: false,
                static_wallpaper_id: "win11-bloom",
                live_wallpaper_id: "aurora-borealis",
            }
        );
        assert_eq!(
            preset_for(OsMode::Win10, true),
            StylePreset {
                style: "oxid",
                align_left: true,
                start_left: true,
                tray_all: true,
                floating: true,
                static_wallpaper_id: "win10-hero",
                live_wallpaper_id: "orbital-constellation",
            }
        );
        assert_eq!(
            preset_for(OsMode::Win11, true),
            StylePreset {
                style: "oxid",
                align_left: false,
                start_left: false,
                tray_all: false,
                floating: true,
                static_wallpaper_id: "win11-bloom",
                live_wallpaper_id: "aurora-borealis",
            }
        );
    }

    #[test]
    fn extract_cli_flags_parses_options_without_dropping_other_args() {
        let raw: Vec<String> = ["install", "all", "--win10", "--oxid", "--live-wallpaper", "--yes"]
            .into_iter()
            .map(String::from)
            .collect();
        let (rest, opts, exp, touched) = extract_cli_flags(&raw, OsMode::Win11);
        assert_eq!(rest, vec!["install", "all", "--yes"]);
        assert_eq!(exp, Some(OsMode::Win10));
        assert!(touched);
        assert_eq!(
            opts,
            SetupOptions {
                os_mode: OsMode::Win10,
                install_wallpapers: true,
                enable_live_wallpaper: true,
                oxid_glass: true,
                replace_explorer: false,
            }
        );

        let no_wp: Vec<String> = ["install", "topbar", "--live-wallpaper", "--no-wallpapers", "--replace-explorer"]
            .into_iter()
            .map(String::from)
            .collect();
        let (rest2, opts2, exp2, touched2) = extract_cli_flags(&no_wp, OsMode::Win11);
        assert_eq!(rest2, vec!["install", "topbar"]);
        assert_eq!(exp2, None);
        assert!(!touched2);
        assert!(!opts2.install_wallpapers && !opts2.enable_live_wallpaper && opts2.replace_explorer);
    }

    #[test]
    fn target_wallpaper_size_adapts_to_1080p_1440p_and_4k() {
        assert_eq!(target_wallpaper_size(0, 0), (1920, 1080));
        assert_eq!(target_wallpaper_size(1366, 768), (1921, 1080));
        assert_eq!(target_wallpaper_size(1280, 720), (1920, 1080));
        assert_eq!(target_wallpaper_size(1920, 1080), (1920, 1080));
        assert_eq!(target_wallpaper_size(2560, 1440), (2560, 1440));
        assert_eq!(target_wallpaper_size(3440, 1440), (3440, 1440));
        assert_eq!(target_wallpaper_size(3840, 2160), (3840, 2160));
        assert_eq!(target_wallpaper_size(5120, 2880), (3840, 2160));
    }

    #[test]
    fn default_gui_wallpaper_opts_enables_on_fresh_pc_and_respects_we() {
        assert_eq!(default_gui_wallpaper_opts(false, false, false, false), (true, true));
        assert_eq!(default_gui_wallpaper_opts(false, false, false, true), (false, false));
        assert_eq!(default_gui_wallpaper_opts(true, true, false, false), (true, false));
        assert_eq!(default_gui_wallpaper_opts(true, true, true, false), (true, true));
        assert_eq!(default_gui_wallpaper_opts(true, false, false, false), (false, false));
        assert_eq!(default_gui_wallpaper_opts(true, true, true, true), (true, false));
    }
}
