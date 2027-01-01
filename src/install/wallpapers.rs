//! Default static & FrameRust live wallpaper pack installation, Windows 10/11 profile application,
//! and clean rollback restoring the user's previous desktop wallpaper.
use crate::*;

pub(crate) static ACTIVE_SETUP_OPTS: Mutex<Option<profile::SetupOptions>> = Mutex::new(None);

pub(crate) fn current_setup_opts() -> profile::SetupOptions {
    ACTIVE_SETUP_OPTS
        .lock()
        .unwrap()
        .unwrap_or_else(|| profile::SetupOptions::new(detect_saved_os_mode()))
}

pub(crate) fn set_active_setup_opts(opts: profile::SetupOptions) {
    *ACTIVE_SETUP_OPTS.lock().unwrap() = Some(opts);
}

pub(crate) fn detect_saved_os_mode() -> profile::OsMode {
    let f = program_data().join(r"Rustdows\os-profile.txt");
    if let Ok(s) = fs::read_to_string(f) {
        if let Some(m) = profile::OsMode::parse(&s) {
            return m;
        }
    }
    profile::OsMode::from_build(i18n::windows_build())
}

pub(crate) const FRAMERUST_LNK: &str = "Rustdows FrameRust";

pub(crate) fn wp_dir() -> PathBuf {
    program_files().join("rustdows-wallpapers")
}

pub(crate) fn wp_data_dir() -> PathBuf {
    program_data().join(r"Rustdows\Wallpapers")
}

fn wp_journal_file() -> PathBuf {
    program_files().join(r"Rustdows\journal\wallpapers.txt")
}

pub(crate) fn wp_installed() -> bool {
    wp_dir().join("rs-wallpaper.exe").is_file() && wp_data_dir().join("manifest.txt").is_file()
}

fn expand_basic_env(path: &str) -> String {
    let mut out = path.to_string();
    for key in ["SystemDrive", "SystemRoot", "USERPROFILE", "WINDIR"] {
        let token = format!("%{key}%");
        if let Some(val) = env::var_os(key).map(|v| v.to_string_lossy().into_owned()) {
            let low = out.to_ascii_lowercase();
            let tlow = token.to_ascii_lowercase();
            if let Some(pos) = low.find(&tlow) {
                out.replace_range(pos..pos + token.len(), &val);
            }
        }
    }
    out
}

fn user_profile_dir() -> Option<PathBuf> {
    if let Some(sid) = env::var(i18n::reg::SID_ENV).ok().filter(|s| i18n::reg::valid_sid(s)) {
        if let Some(p) = reg_str(&format!(r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"), "ProfileImagePath") {
            let pb = PathBuf::from(expand_basic_env(&p));
            if pb.is_dir() {
                return Some(pb);
            }
        }
    }
    env::var_os("USERPROFILE").map(PathBuf::from).filter(|p| p.is_dir())
}

/// Detects the largest real physical monitor resolution (e.g., 3840x2160 on 4K regardless of DPI scaling)
/// so generated default wallpapers render crisp on 1080p, 1440p, ultrawide, and 4K displays.
fn detect_wallpaper_resolution() -> (u32, u32) {
    unsafe extern "system" fn cb(m: HMONITOR, _dc: HDC, _rc: *mut RECT, out: LPARAM) -> i32 {
        unsafe {
            let mut mi: MONITORINFOEXW = zeroed();
            mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut mi.monitorInfo) != 0 {
                let mut dm: DEVMODEW = zeroed();
                dm.dmSize = size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(mi.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
                    let best = &mut *(out as *mut (u32, u32));
                    if (dm.dmPelsWidth as u64) * (dm.dmPelsHeight as u64) > (best.0 as u64) * (best.1 as u64) {
                        *best = (dm.dmPelsWidth, dm.dmPelsHeight);
                    }
                }
            }
            1
        }
    }
    let mut best = (0u32, 0u32);
    unsafe {
        EnumDisplayMonitors(null_mut(), null(), Some(cb), &mut best as *mut _ as LPARAM);
        if best.0 == 0 || best.1 == 0 {
            let mut dm: DEVMODEW = zeroed();
            dm.dmSize = size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
                best = (dm.dmPelsWidth, dm.dmPelsHeight);
            }
        }
    }
    profile::target_wallpaper_size(best.0, best.1)
}

fn user_local_appdata() -> Option<PathBuf> {
    user_profile_dir()
        .map(|p| p.join(r"AppData\Local"))
        .filter(|p| p.is_dir())
        .or_else(|| env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

fn user_appdata() -> Option<PathBuf> {
    user_profile_dir()
        .map(|p| p.join(r"AppData\Roaming"))
        .filter(|p| p.is_dir())
        .or_else(|| env::var_os("APPDATA").map(PathBuf::from))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::copy(&tmp, path);
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

/// Applies the chosen Windows 10 / Windows 11 (+ optional Oxid glass) profile to `%ProgramData%\Rustdows\*.txt`
/// and grants standard users modify access so `rust-settings` can change them unelevated later.
pub(crate) fn apply_selected_os_profile(opts: profile::SetupOptions) -> Result<(), String> {
    let dir = program_data().join("Rustdows");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let preset = profile::preset_for(opts.os_mode, opts.oxid_glass);
    let files = [
        ("os-profile.txt", opts.os_mode.as_str().to_string()),
        ("style.txt", preset.style.to_string()),
        ("align-left.txt", if preset.align_left { "1" } else { "0" }.to_string()),
        ("start-left.txt", if preset.start_left { "1" } else { "0" }.to_string()),
        ("tray-all.txt", if preset.tray_all { "1" } else { "0" }.to_string()),
        ("floating.txt", if preset.floating { "1" } else { "0" }.to_string()),
    ];
    for (name, val) in files {
        let p = dir.join(name);
        write_atomic(&p, format!("{val}\n").as_bytes()).map_err(|e| format!("{}: {e}", p.display()))?;
        let p_str = p.display().to_string();
        let _ = run("icacls", &[&p_str, "/grant", "*S-1-5-32-545:(M)", "/Q"]);
    }
    if opts.oxid_glass {
        let glass_path = dir.join("glass.txt");
        if !glass_path.is_file() {
            let body = i18n::style::glass_text(&i18n::style::GLASS_DEFAULT);
            soft("glass.txt", write_atomic(&glass_path, body.as_bytes()).map_err(|e| format!("{}: {e}", glass_path.display())));
            let g_str = glass_path.display().to_string();
            let _ = run("icacls", &[&g_str, "/grant", "*S-1-5-32-545:(M)", "/Q"]);
        }
    }
    i18n::style::reload();
    i18n::style::broadcast();
    Ok(())
}

/// Installs `rs-wallpaper.exe`, generates & installs the 8 static BMPs + 6 FrameRust MIT live catalog scenes,
/// seeds `%LOCALAPPDATA%\frame-rust\catalog`, and applies the chosen OS profile wallpaper.
pub(crate) fn wp_install() -> Result<(), String> {
    let opts = current_setup_opts();
    let preset = profile::preset_for(opts.os_mode, opts.oxid_glass);

    with_payload(&["rs-wallpaper.exe"], |d| {
        let src = d.join("rs-wallpaper.exe");
        let dst = wp_dir().join("rs-wallpaper.exe");
        let st_copy = st_dir().join("rs-wallpaper.exe");
        i18n::proc::kill_exe(&dst);
        if st_dir().is_dir() {
            i18n::proc::kill_exe(&st_copy);
        }
        fs::create_dir_all(wp_dir()).map_err(|e| e.to_string())?;
        put(&src, &dst)?;
        if st_dir().is_dir() {
            soft("rust-settings/rs-wallpaper.exe", put(&src, &st_copy));
        }
        soft(
            FRAMERUST_LNK,
            shortcut(&start_lnk(FRAMERUST_LNK), &dst, "--ui"),
        );
        Ok(())
    })?;

    let (wp_w, wp_h) = detect_wallpaper_resolution();
    log(&format!("wallpapers: rendering pack at {wp_w}x{wp_h}"));
    i18n::frame_catalog::install_pack_into(&wp_data_dir(), wp_w, wp_h)?;
    let wp_root_str = wp_data_dir().display().to_string();
    let _ = run("icacls", &[&wp_root_str, "/grant", "*S-1-5-32-545:(OI)(CI)RX", "/Q"]);

    let local_ad = user_local_appdata();
    let roaming_ad = user_appdata();
    if i18n::live_wallpaper::wallpaper_engine_running() {
        log("wallpapers: Wallpaper Engine is running; skipping static/FrameRust/live wallpaper changes");
        soft("wallpapers", Err("Wallpaper Engine çalışıyor: mevcut duvar kâğıdına müdahale edilmedi".into()));
        return Ok(());
    }
    if let Some(la) = &local_ad {
        soft("frame-rust catalog", i18n::frame_catalog::seed_frame_rust_user_catalog(la));
    }

    // Save the user's previous static wallpaper path once before replacing it
    let journal = wp_journal_file();
    if !journal.is_file() {
        let prev = reg_str(r"HKCU\Control Panel\Desktop", "WallPaper").unwrap_or_default();
        if let Some(parent) = journal.parent() {
            let _ = fs::create_dir_all(parent);
        }
        soft("wallpaper journal", fs::write(&journal, prev).map_err(|e| e.to_string()));
    }

    let static_bmp = wp_data_dir().join("static").join(format!("{}.bmp", preset.static_wallpaper_id));
    if static_bmp.is_file() {
        if !i18n::wallpaper::set(&static_bmp.to_string_lossy()) {
            soft("static wallpaper", Err(format!("could not apply {}", static_bmp.display())));
        }
    }

    if opts.enable_live_wallpaper {
        let slug = preset.live_wallpaper_id;
        let fr_exe = i18n::frame_catalog::find_frame_rust_exe_for_user(local_ad.as_deref());
        let fr_running = !i18n::proc::pids("frame-rust.exe").is_empty();
        match (fr_exe.filter(|_| fr_running), roaming_ad, local_ad) {
            (Some(fr), Some(ad), Some(la)) => {
                soft("frame-rust live", i18n::frame_catalog::activate_frame_rust(&fr, &ad, &la, Path::new(slug)));
            }
            (_, Some(ad), _) => {
                let player = wp_dir().join("rs-wallpaper.exe");
                let live_file = ad.join(r"Rustdows\wallpaper.txt");
                let mut live = fs::read_to_string(&live_file)
                    .map(|s| i18n::live_wallpaper::Live::parse(&s))
                    .unwrap_or_default();
                let updated = if !live.active() {
                    live.set_video(None, &format!("catalog:{slug}"));
                    write_atomic(&live_file, live.text().as_bytes())
                } else {
                    Ok(())
                };
                match updated {
                    Ok(()) => {
                        if let Some(parent) = live_file.parent() {
                            let p_str = parent.display().to_string();
                            let _ = run("icacls", &[&p_str, "/grant", "*S-1-5-32-545:(OI)(CI)M", "/Q"]);
                        }
                        if live_file.is_file() {
                            let f_str = live_file.display().to_string();
                            let _ = run("icacls", &[&f_str, "/grant", "*S-1-5-32-545:(M)", "/Q"]);
                        }
                        if !i18n::live_wallpaper::external_frame_rust_playing() {
                            let cmd = format!("\"{}\" --player", player.display());
                            soft("RustdowsWallpaper run key", run("reg", &["add", RUN_KEY, "/v", "RustdowsWallpaper", "/t", "REG_SZ", "/d", &cmd, "/f"]));
                            if !i18n::launch::executable_args(&player, &["--player"]) {
                                soft("rs-wallpaper launch", Err(format!("could not launch {}", player.display())));
                            }
                        }
                    }
                    Err(e) => soft("wallpaper.txt", Err(e.to_string())),
                }
            }
            _ => soft("frame-rust live", Err("user AppData directory could not be resolved".into())),
        }
    }
    Ok(())
}

pub(crate) fn wp_uninstall() -> Result<(), String> {
    let player = wp_dir().join("rs-wallpaper.exe");
    i18n::proc::kill_exe(&player);
    let local_ad = user_local_appdata();
    let roaming_ad = user_appdata();
    if let Some(ad) = &roaming_ad {
        let live_file = ad.join(r"Rustdows\wallpaper.txt");
        if let Ok(raw) = fs::read_to_string(&live_file) {
            let mut live = i18n::live_wallpaper::Live::parse(&raw);
            if live.active() {
                live.set_video(None, "");
                let _ = write_atomic(&live_file, live.text().as_bytes());
            }
        }
        // Only stop FrameRust if it is currently playing one of Rustdows's built-in catalog scenes.
        if let Some(wp) = i18n::frame_catalog::active_frame_rust_wallpaper(ad) {
            let low = wp.replace('/', r"\").to_ascii_lowercase();
            if low.contains(r"\frame-rust\catalog\") {
                if let Some(fr) = i18n::frame_catalog::find_frame_rust_exe_for_user(local_ad.as_deref()) {
                    i18n::frame_catalog::deactivate_frame_rust(&fr, ad);
                }
            }
        }
    }
    if let Some(run_val) = reg_str(RUN_KEY, "RustdowsWallpaper") {
        let low = run_val.to_ascii_lowercase();
        if low.contains("rustdows-wallpapers") || low.contains("rs-wallpaper.exe") {
            let _ = run("reg", &["delete", RUN_KEY, "/v", "RustdowsWallpaper", "/f"]);
        }
    }
    let journal = wp_journal_file();
    if let Ok(prev) = fs::read_to_string(&journal) {
        let prev = prev.trim();
        if !prev.is_empty() && Path::new(prev).is_file() {
            let _ = i18n::wallpaper::set(prev);
        }
        let _ = fs::remove_file(&journal);
    }
    let _ = fs::remove_dir_all(wp_data_dir());
    let _ = fs::remove_dir_all(wp_dir());
    if !st_dir().join("rs-wallpaper.exe").is_file() {
        let _ = fs::remove_file(start_lnk(FRAMERUST_LNK));
    }
    Ok(())
}
