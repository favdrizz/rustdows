//! Dedicated Apple/Oxid-styled `Rustdows Recorder Studio` window.
//! Runs on its own thread so the dock and keyboard hook never stall.

use super::{
    audio::{self, AppTarget, LiveAudioControls},
    cfg::{AppAudioMode, CaptureMode, Countdown, FpsChoice, MonitorInfo, NoiseGate, QualityPreset, RecorderConfig, VideoCodec, list_monitors},
    plan,
};
use rustdows_common::{
    audio::{Dev as AudioDev, devices as audio_devices},
    style::{icon_face, pal, rgb, ui_face},
};
use std::{
    cell::RefCell,
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext},
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE},
        WindowsAndMessaging::*,
    },
};

const W_LOGICAL: i32 = 600;
const H_LOGICAL: i32 = 668;
const VU_TIMER: usize = 1;

static OPEN: AtomicBool = AtomicBool::new(false);
static STUDIO_HW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Close,
    Mode(CaptureMode),
    WinPick,
    WinRefresh,
    MonPick,
    Fps(FpsChoice),
    Quality(QualityPreset),
    Codec(VideoCodec),
    AppAudio(AppAudioMode),
    AudioAppPick,
    AppVolSlide,
    MicToggle,
    MicPick,
    MicVolSlide,
    NoiseGate(NoiseGate),
    SeparateWav,
    Cursor,
    ClickRing,
    HideBorder,
    HideHud,
    Countdown(Countdown),
    DirPick,
    DirOpen,
    StartStop,
}

struct StudioState {
    dpi: i32,
    cfg: RecorderConfig,
    monitors: Vec<MonitorInfo>,
    windows: Vec<AppTarget>,
    mics: Vec<AudioDev>,
    selected_win: usize,
    selected_audio_app: usize,
    live: Arc<LiveAudioControls>,
    probe_stop: Arc<AtomicBool>,
    probe_thread: Option<thread::JoinHandle<()>>,
    hits: Vec<(RECT, Hit)>,
    hover: Option<Hit>,
    drag: u8, // 0 none, 1 app vol, 2 mic vol
}

thread_local! {
    static ST: RefCell<Option<StudioState>> = const { RefCell::new(None) };
}

pub(crate) fn open_studio() {
    let existing = STUDIO_HW.load(Relaxed) as HWND;
    if OPEN.load(Relaxed) && !existing.is_null() && unsafe { IsWindow(existing) } != 0 {
        unsafe { crate::force_fg(existing) };
        return;
    }
    if OPEN.swap(true, Relaxed) {
        return;
    }
    thread::spawn(|| {
        unsafe { run_studio() };
        STUDIO_HW.store(0, Relaxed);
        OPEN.store(false, Relaxed);
    });
}

fn px(v: i32, dpi: i32) -> i32 {
    v * dpi / 96
}

fn r_dpi(l: i32, t: i32, r: i32, b: i32, dpi: i32) -> RECT {
    RECT { left: px(l, dpi), top: px(t, dpi), right: px(r, dpi), bottom: px(b, dpi) }
}

unsafe fn font(dpi: i32, sz: i32, weight: i32) -> HFONT {
    CreateFontW(-px(sz, dpi), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, crate::wide(ui_face()).as_ptr())
}

unsafe fn ico(dpi: i32, sz: i32) -> HFONT {
    CreateFontW(-px(sz, dpi), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, crate::wide(icon_face()).as_ptr())
}

fn restart_probe(s: &mut StudioState) {
    s.probe_stop.store(true, Relaxed);
    if let Some(t) = s.probe_thread.take() {
        let _ = t.join();
    }
    if super::running() {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    s.probe_stop = stop.clone();
    let live = s.live.clone();
    let app_mode = s.cfg.app_audio;
    let target_pid = audio_target_pid(s);
    let mic_on = s.cfg.mic_enabled;
    let mic_id = s.cfg.mic_device_id.clone();
    s.probe_thread = Some(thread::spawn(move || unsafe {
        audio::probe_vu_tick(app_mode, target_pid, mic_on, &mic_id, &live, &stop);
    }));
}

fn audio_target_pid(s: &StudioState) -> u32 {
    if s.cfg.mode == CaptureMode::Window && s.selected_audio_app == 0 {
        s.windows.get(s.selected_win).map_or(0, |w| w.pid)
    } else if s.selected_audio_app > 0 {
        s.windows.get(s.selected_audio_app - 1).map_or(0, |w| w.pid)
    } else {
        s.windows.first().map_or(0, |w| w.pid)
    }
}

unsafe fn run_studio() {
    SetThreadDpiAwarenessContext(-4isize as _);
    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    let cfg = RecorderConfig::load();
    let monitors = list_monitors();
    let windows = audio::list_audio_target_apps();
    let mics = audio_devices(true);
    let live = Arc::new(LiveAudioControls::from_cfg(&cfg));

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(mon, &mut mi);
    let (mut dpi, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
    let dpi = dpi.max(96) as i32;

    let mut st = StudioState {
        dpi,
        cfg,
        monitors,
        windows,
        mics,
        selected_win: 0,
        selected_audio_app: 0,
        live,
        probe_stop: Arc::new(AtomicBool::new(false)),
        probe_thread: None,
        hits: Vec::new(),
        hover: None,
        drag: 0,
    };
    restart_probe(&mut st);
    ST.set(Some(st));

    let hi = GetModuleHandleW(null());
    let cls = crate::wide("RustdowsRecStudio");
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(studio_proc);
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = cls.as_ptr();
    RegisterClassW(&wc);

    let (w, h) = (px(W_LOGICAL, dpi), px(H_LOGICAL, dpi));
    let x = (mi.rcWork.left + mi.rcWork.right - w) / 2;
    let y = (mi.rcWork.top + mi.rcWork.bottom - h) / 2;
    let hw = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        cls.as_ptr(),
        crate::wide("Rustdows Recorder Studio").as_ptr(),
        WS_POPUP | WS_VISIBLE,
        x,
        y,
        w,
        h,
        null_mut(),
        null_mut(),
        hi,
        null(),
    );
    if hw.is_null() {
        if let Some(s) = ST.take() {
            s.probe_stop.store(true, Relaxed);
        }
        return;
    }
    STUDIO_HW.store(hw as isize, Relaxed);
    let dark: i32 = 1;
    let round: i32 = 2; // DWMWCP_ROUND
    let border: u32 = rgb(58, 58, 66);
    DwmSetWindowAttribute(hw, 20, &dark as *const _ as *const _, 4);
    DwmSetWindowAttribute(hw, 33, &round as *const _ as *const _, 4);
    DwmSetWindowAttribute(hw, 34, &border as *const _ as *const _, 4);
    if ST.with_borrow(|s| s.as_ref().is_some_and(|st| st.cfg.hide_hud_in_video)) && super::running() {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE);
    }
    crate::force_fg(hw);
    SetTimer(hw, VU_TIMER, 40, None);

    let mut m: MSG = zeroed();
    while rustdows_common::msg::next(&mut m) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    if let Some(mut s) = ST.take() {
        s.probe_stop.store(true, Relaxed);
        if let Some(t) = s.probe_thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn draw_pill(dc: HDC, rc: RECT, label: &str, active: bool, hovered: bool, rad: i32, f: HFONT, active_col: u32) {
    let bg = if active {
        active_col
    } else if hovered {
        rgb(58, 58, 68)
    } else {
        rgb(40, 40, 48)
    };
    crate::mac::fill_round(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, rad as f32, bg, 1.0);
    SelectObject(dc, f);
    SetTextColor(dc, if active { rgb(255, 255, 255) } else { rgb(218, 218, 226) });
    let mut tr = rc;
    DrawTextW(dc, crate::wide(label).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

unsafe fn draw_card(dc: HDC, rc: RECT, dpi: i32) {
    crate::mac::fill_round(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, px(12, dpi) as f32, rgb(30, 30, 36), 1.0);
}

unsafe fn draw_vu(dc: HDC, rc: RECT, peak_0_1000: u32, dpi: i32) {
    let h = (rc.bottom - rc.top) as f32;
    let w = (rc.right - rc.left) as f32;
    crate::mac::fill_round(dc, rc.left as f32, rc.top as f32, w, h, h * 0.5, rgb(44, 44, 52), 1.0);
    let frac = (peak_0_1000 as f32 / 1000.0).clamp(0.0, 1.0);
    if frac > 0.01 {
        let col = if frac > 0.88 {
            rgb(255, 69, 58)
        } else if frac > 0.65 {
            rgb(255, 214, 10)
        } else {
            rgb(48, 209, 88)
        };
        let fw = (w * frac).max(px(4, dpi) as f32).min(w);
        crate::mac::fill_round(dc, rc.left as f32, rc.top as f32, fw, h, h * 0.5, col, 1.0);
    }
}

unsafe fn draw_slider(dc: HDC, rc: RECT, frac: f32, accent: u32) {
    let cy = (rc.top + rc.bottom) as f32 * 0.5;
    let th = 6.0f32;
    let w = (rc.right - rc.left) as f32;
    crate::mac::fill_round(dc, rc.left as f32, cy - th * 0.5, w, th, th * 0.5, rgb(52, 52, 62), 1.0);
    let fw = (w * frac.clamp(0.0, 1.0)).max(th);
    crate::mac::fill_round(dc, rc.left as f32, cy - th * 0.5, fw, th, th * 0.5, accent, 1.0);
    let kd = 14.0f32;
    let kx = (rc.left as f32 + w * frac.clamp(0.0, 1.0) - kd * 0.5).clamp(rc.left as f32, rc.right as f32 - kd);
    crate::mac::fill_round(dc, kx, cy - kd * 0.5, kd, kd, kd * 0.5, rgb(255, 255, 255), 1.0);
}

unsafe fn paint_studio(hw: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(hw, &mut ps);
    let mut c: RECT = zeroed();
    GetClientRect(hw, &mut c);
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, c.right, c.bottom));
    let old = SelectObject(dc, bmp);

    let bg = CreateSolidBrush(rgb(20, 20, 24));
    FillRect(dc, &c, bg);
    DeleteObject(bg);
    SetBkMode(dc, TRANSPARENT as i32);

    ST.with_borrow_mut(|slot| {
        let Some(s) = slot.as_mut() else { return };
        let dpi = s.dpi;
        let accent = pal().accent;
        let mut hits = Vec::with_capacity(32);
        let hov = s.hover;
        let push = |hits: &mut Vec<(RECT, Hit)>, rc: RECT, h: Hit| {
            hits.push((rc, h));
            (rc, hov == Some(h))
        };

        let f_title = font(dpi, 16, 700);
        let f_sec = font(dpi, 12, 600);
        let f_txt = font(dpi, 12, 500);
        let f_sm = font(dpi, 11, 400);
        let f_ico = ico(dpi, 13);

        // Header
        let dot = px(11, dpi) as f32;
        crate::mac::fill_round(dc, px(22, dpi) as f32, px(23, dpi) as f32, dot, dot, dot * 0.5, rgb(255, 69, 58), 1.0);
        SelectObject(dc, f_title);
        SetTextColor(dc, rgb(245, 245, 248));
        DrawTextW(dc, crate::wide("Rustdows Recorder Studio").as_ptr(), -1, &mut r_dpi(42, 14, 480, 38, dpi), DT_SINGLELINE | DT_VCENTER);
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(156, 156, 170));
        DrawTextW(dc, crate::wide(t!("Чистый Rust · Аппаратный MFT · Без NVIDIA", "Pure Rust · Hardware MFT · Zero NVIDIA", tr: "Saf Rust · Donanım Kodlayıcı · Sıfır NVIDIA · Vanguard Uyumlu")).as_ptr(), -1, &mut r_dpi(42, 36, 510, 54, dpi), DT_SINGLELINE | DT_VCENTER);
        let (close_r, close_h) = push(&mut hits, r_dpi(W_LOGICAL - 48, 16, W_LOGICAL - 18, 46, dpi), Hit::Close);
        draw_pill(dc, close_r, "\u{E8BB}", false, close_h, px(8, dpi), f_ico, accent);

        // Card 1: Source
        draw_card(dc, r_dpi(18, 64, W_LOGICAL - 18, 162, dpi), dpi);
        SelectObject(dc, f_sec);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Источник записи", "Capture source", tr: "Kayıt Kaynağı")).as_ptr(), -1, &mut r_dpi(32, 72, 300, 92, dpi), DT_SINGLELINE | DT_VCENTER);

        let mw = (W_LOGICAL - 64 - 16) / 3;
        for (i, (m, lbl)) in [
            (CaptureMode::Window, t!("Окно программы", "App window", tr: "Uygulama Penceresi")),
            (CaptureMode::Monitor, t!("Весь экран", "Full monitor", tr: "Tam Ekran")),
            (CaptureMode::Region, t!("Область", "Region", tr: "Özel Bölge")),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (mw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 96, x + mw, 124, dpi), Hit::Mode(m));
            draw_pill(dc, rc, lbl, s.cfg.mode == m, h, px(8, dpi), f_txt, accent);
        }

        match s.cfg.mode {
            CaptureMode::Window => {
        let wlabel = s.windows.get(s.selected_win).map(|w| format!("{}  ({})", w.title, w.exe)).unwrap_or_else(|| t!("Нет открытых окон", "No open windows", tr: "Açık pencere yok").into());
                let (rc, h) = push(&mut hits, r_dpi(32, 130, W_LOGICAL - 74, 154, dpi), Hit::WinPick);
                draw_pill(dc, rc, &wlabel, false, h, px(7, dpi), f_sm, accent);
                let (rr, rh) = push(&mut hits, r_dpi(W_LOGICAL - 68, 130, W_LOGICAL - 32, 154, dpi), Hit::WinRefresh);
                draw_pill(dc, rr, "\u{E72C}", false, rh, px(7, dpi), f_ico, accent);
            }
            CaptureMode::Monitor => {
                let mlabel = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map(|m| m.label.as_str()).unwrap_or("Monitor 1");
                let (rc, h) = push(&mut hits, r_dpi(32, 130, W_LOGICAL - 32, 154, dpi), Hit::MonPick);
                draw_pill(dc, rc, mlabel, false, h, px(7, dpi), f_sm, accent);
            }
            CaptureMode::Region => {
                SelectObject(dc, f_sm);
                SetTextColor(dc, rgb(164, 164, 178));
                DrawTextW(dc, crate::wide(t!("После нажатия «Начать» выберите область экрана мышью.", "Click Start Recording to draw a custom capture region.", tr: "Kaydı Başlat'a basınca ekrandan istediğin bölgeyi seçeceksin.")).as_ptr(), -1, &mut r_dpi(34, 130, W_LOGICAL - 34, 154, dpi), DT_SINGLELINE | DT_VCENTER);
            }
        }

        // Card 2: Video FPS, Quality, Codec
        draw_card(dc, r_dpi(18, 172, W_LOGICAL - 18, 286, dpi), dpi);
        let mon_hz = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map_or(60, |m| m.hz);
        let resolved_fps = s.cfg.fps.resolve(mon_hz);
        let (rw, rh) = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map_or((1920, 1080), |m| (m.rect.2 - m.rect.0, m.rect.3 - m.rect.1));
        let est_bps = plan::bitrate_for(rw, rh, resolved_fps, s.cfg.quality, s.cfg.codec);

        SelectObject(dc, f_sec);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Видео и частота кадров", "Video & Frame Rate", tr: "Görüntü & FPS Kalitesi")).as_ptr(), -1, &mut r_dpi(32, 180, 320, 200, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(135, 195, 255));
        DrawTextW(dc, crate::wide(&format!("~{} Mbps · BT.709", est_bps / 1_000_000)).as_ptr(), -1, &mut r_dpi(340, 180, W_LOGICAL - 32, 200, dpi), DT_SINGLELINE | DT_RIGHT | DT_VCENTER);

        let fw = (W_LOGICAL - 64 - 18) / 4;
        let hz_lbl = format!("{mon_hz} Hz");
        for (i, (fc, lbl)) in [
            (FpsChoice::Fps30, "30 FPS"),
            (FpsChoice::Fps60, "60 FPS"),
            (FpsChoice::Fps120, "120 FPS"),
            (FpsChoice::MonitorNative, hz_lbl.as_str()),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (fw + 6);
            let (rc, h) = push(&mut hits, r_dpi(x, 204, x + fw, 230, dpi), Hit::Fps(fc));
            draw_pill(dc, rc, lbl, s.cfg.fps == fc, h, px(7, dpi), f_txt, accent);
        }

        for (i, (q, lbl)) in [
            (QualityPreset::ScreenIdentical, t!("Как на экране", "Screen-identical", tr: "Ekranla Birebir")),
            (QualityPreset::High, t!("Высокое", "High", tr: "Yüksek")),
            (QualityPreset::Balanced, t!("Баланс", "Balanced", tr: "Dengeli")),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (mw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 236, x + mw, 260, dpi), Hit::Quality(q));
            draw_pill(dc, rc, lbl, s.cfg.quality == q, h, px(7, dpi), f_sm, accent);
        }

        let cw = (W_LOGICAL - 64 - 8) / 2;
        for (i, (co, lbl)) in [
            (VideoCodec::AutoHevc, t!("Аппаратный HEVC (Авто)", "Auto Hardware HEVC", tr: "Otomatik Donanım (HEVC)")),
            (VideoCodec::H264, "H.264 High Level 5.2"),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (cw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 264, x + cw, 282, dpi), Hit::Codec(co));
            draw_pill(dc, rc, lbl, s.cfg.codec == co, h, px(6, dpi), f_sm, rgb(64, 96, 170));
        }

        // Card 3: Audio & Optional Microphone
        draw_card(dc, r_dpi(18, 296, W_LOGICAL - 18, 494, dpi), dpi);
        SelectObject(dc, f_sec);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Звук программы и микрофон", "App Audio & Microphone", tr: "Program Sesi & Opsiyonel Mikrofon")).as_ptr(), -1, &mut r_dpi(32, 304, 420, 324, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);

        for (i, (am, lbl)) in [
            (AppAudioMode::TargetAppOnly, t!("Только эта программа", "Target app only", tr: "Sadece Seçili Program")),
            (AppAudioMode::FullSystem, t!("Вся система", "Full system", tr: "Tüm Sistem Sesi")),
            (AppAudioMode::Muted, t!("Без звука", "Muted", tr: "Sessiz")),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (mw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 328, x + mw, 354, dpi), Hit::AppAudio(am));
            draw_pill(dc, rc, lbl, s.cfg.app_audio == am, h, px(7, dpi), f_sm, accent);
        }

        if s.cfg.app_audio == AppAudioMode::TargetAppOnly {
            let audio_label = if s.selected_audio_app == 0 && s.cfg.mode == CaptureMode::Window {
                s.windows.get(s.selected_win).map(|w| format!("{} (PID {})", w.exe, w.pid)).unwrap_or_else(|| t!("Авто (окно записи)", "Auto (recorded window)", tr: "Otomatik (kayıt penceresi)").into())
            } else if s.selected_audio_app > 0 {
                s.windows.get(s.selected_audio_app - 1).map(|w| format!("{} — {} (PID {})", w.exe, w.title, w.pid)).unwrap_or_default()
            } else {
                s.windows.first().map(|w| format!("{} (PID {})", w.exe, w.pid)).unwrap_or_else(|| t!("Выберите программу", "Select app", tr: "Program seç").into())
            };
            let (rc, h) = push(&mut hits, r_dpi(32, 360, W_LOGICAL - 32, 382, dpi), Hit::AudioAppPick);
            draw_pill(dc, rc, &format!("{}  {}", t!("Звук:", "Audio:", tr: "Ses Kaynağı:"), audio_label), false, h, px(6, dpi), f_sm, accent);
        }

        // App volume slider + VU bar
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(198, 198, 210));
        let av = s.live.app_gain_pct.load(Relaxed);
        DrawTextW(dc, crate::wide(&format!("{} {}%", t!("Громкость", "Vol", tr: "Program"), av)).as_ptr(), -1, &mut r_dpi(32, 388, 128, 408, dpi), DT_SINGLELINE | DT_VCENTER);
        let (av_r, _) = push(&mut hits, r_dpi(132, 388, 360, 408, dpi), Hit::AppVolSlide);
        draw_slider(dc, av_r, av as f32 / 150.0, accent);
        draw_vu(dc, r_dpi(372, 394, W_LOGICAL - 32, 402, dpi), s.live.app_peak_vu.load(Relaxed), dpi);

        // Divider
        let div = CreateSolidBrush(rgb(46, 46, 54));
        FillRect(dc, &r_dpi(32, 414, W_LOGICAL - 32, 415, dpi), div);
        DeleteObject(div);

        // Optional Mic toggle
        let mic_on = s.cfg.mic_enabled;
        let (mt_r, mt_h) = push(&mut hits, r_dpi(32, 422, 184, 448, dpi), Hit::MicToggle);
        draw_pill(
            dc,
            mt_r,
            if mic_on { t!("Микрофон: Вкл", "Mic: ON", tr: "Mikrofon: Açık") } else { t!("Микрофон: Выкл", "Mic: OFF", tr: "Mikrofon: Kapalı") },
            mic_on,
            mt_h,
            px(7, dpi),
            f_sm,
            rgb(48, 180, 82),
        );
        if mic_on {
            let mname = if s.cfg.mic_device_id.is_empty() {
                s.mics.iter().find(|d| d.default).map(|d| d.name.as_str()).unwrap_or(t!("По умолчанию", "Default mic", tr: "Varsayılan mikrofon"))
            } else {
                s.mics.iter().find(|d| d.id == s.cfg.mic_device_id).map(|d| d.name.as_str()).unwrap_or(t!("По умолчанию", "Default mic", tr: "Varsayılan mikrofon"))
            };
            let (md_r, md_h) = push(&mut hits, r_dpi(192, 422, W_LOGICAL - 32, 448, dpi), Hit::MicPick);
            draw_pill(dc, md_r, mname, false, md_h, px(7, dpi), f_sm, accent);

            let mv = s.live.mic_gain_pct.load(Relaxed);
            SelectObject(dc, f_sm);
            SetTextColor(dc, rgb(198, 198, 210));
            DrawTextW(dc, crate::wide(&format!("{} {}%", t!("Мик.", "Mic", tr: "Mikrofon"), mv)).as_ptr(), -1, &mut r_dpi(32, 452, 128, 470, dpi), DT_SINGLELINE | DT_VCENTER);
            let (mv_r, _) = push(&mut hits, r_dpi(132, 452, 360, 470, dpi), Hit::MicVolSlide);
            draw_slider(dc, mv_r, mv as f32 / 200.0, rgb(48, 209, 88));
            draw_vu(dc, r_dpi(372, 457, W_LOGICAL - 32, 465, dpi), s.live.mic_peak_vu.load(Relaxed), dpi);

            // Noise gate & separate WAV stem
            let gx = 32;
            for (i, (ng, lbl)) in [
                (NoiseGate::Off, t!("Шум: Выкл", "Gate: Off", tr: "Kapı: Yok")),
                (NoiseGate::Low, t!("Низк.", "Low", tr: "Düşük")),
                (NoiseGate::Medium, t!("Средн.", "Med", tr: "Orta")),
            ].into_iter().enumerate() {
                let (gr, gh) = push(&mut hits, r_dpi(gx + i as i32 * 88, 472, gx + i as i32 * 88 + 82, 490, dpi), Hit::NoiseGate(ng));
                draw_pill(dc, gr, lbl, s.cfg.noise_gate == ng, gh, px(6, dpi), f_sm, rgb(64, 96, 170));
            }
            let (wr, wh) = push(&mut hits, r_dpi(W_LOGICAL - 220, 472, W_LOGICAL - 32, 490, dpi), Hit::SeparateWav);
            draw_pill(dc, wr, t!("Отдельный .mic.wav", "Separate .mic.wav", tr: "Ayrı .mic.wav Ses İzi"), s.cfg.separate_mic_wav, wh, px(6, dpi), f_sm, rgb(64, 96, 170));
        } else {
            SelectObject(dc, f_sm);
            SetTextColor(dc, rgb(142, 142, 156));
            DrawTextW(dc, crate::wide(t!("Микрофон не открывается, пока вы его не включите.", "Microphone is never opened while disabled.", tr: "Kapalıyken mikrofon aygıtı hiç açılmaz (gizlilik koruması).")).as_ptr(), -1, &mut r_dpi(196, 422, W_LOGICAL - 32, 448, dpi), DT_SINGLELINE | DT_VCENTER);
        }

        // Card 4: Options & Output folder
        draw_card(dc, r_dpi(18, 504, W_LOGICAL - 18, 600, dpi), dpi);
        let tw = (W_LOGICAL - 64 - 18) / 4;
        for (i, (on, lbl, hit)) in [
            (s.cfg.show_cursor, t!("Курсор", "Cursor", tr: "Fare İmleci"), Hit::Cursor),
            (s.cfg.click_highlight, t!("Клики", "Click ring", tr: "Tık Halkası"), Hit::ClickRing),
            (s.cfg.hide_yellow_border, t!("Без рамки", "No border", tr: "Kenarlık Gizle"), Hit::HideBorder),
            (s.cfg.hide_hud_in_video, t!("Скрыть HUD", "Hide HUD", tr: "HUD Gizle"), Hit::HideHud),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (tw + 6);
            let (rc, h) = push(&mut hits, r_dpi(x, 514, x + tw, 538, dpi), hit);
            draw_pill(dc, rc, lbl, on, h, px(7, dpi), f_sm, accent);
        }
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Отсчёт:", "Countdown:", tr: "Geri Sayım:")).as_ptr(), -1, &mut r_dpi(32, 544, 118, 566, dpi), DT_SINGLELINE | DT_VCENTER);
        for (i, (cd, lbl)) in [
            (Countdown::Off, t!("Нет", "Off", tr: "Yok")),
            (Countdown::Sec3, "3 sn"),
            (Countdown::Sec5, "5 sn"),
        ].into_iter().enumerate() {
            let x = 122 + i as i32 * 76;
            let (rc, h) = push(&mut hits, r_dpi(x, 544, x + 70, 566, dpi), Hit::Countdown(cd));
            draw_pill(dc, rc, lbl, s.cfg.countdown == cd, h, px(6, dpi), f_sm, accent);
        }
        let dir_str = s.cfg.output_dir.to_string_lossy();
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(178, 178, 194));
        DrawTextW(dc, crate::wide(&dir_str).as_ptr(), -1, &mut r_dpi(32, 572, W_LOGICAL - 178, 594, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        let (dp_r, dp_h) = push(&mut hits, r_dpi(W_LOGICAL - 172, 572, W_LOGICAL - 92, 594, dpi), Hit::DirPick);
        draw_pill(dc, dp_r, t!("Папка", "Browse", tr: "Seç"), false, dp_h, px(6, dpi), f_sm, accent);
        let (do_r, do_h) = push(&mut hits, r_dpi(W_LOGICAL - 86, 572, W_LOGICAL - 32, 594, dpi), Hit::DirOpen);
        draw_pill(dc, do_r, t!("Откр.", "Open", tr: "Aç"), false, do_h, px(6, dpi), f_sm, accent);

        // Footer CTA
        let rec_on = super::running();
        let sum = format!(
            "{rw}×{rh} · {resolved_fps} FPS · {} · {}",
            match s.cfg.app_audio {
                AppAudioMode::TargetAppOnly => t!("Только программа", "App audio", tr: "Program Sesi"),
                AppAudioMode::FullSystem => t!("Система", "System", tr: "Sistem Sesi"),
                AppAudioMode::Muted => t!("Без звука", "No audio", tr: "Sessiz"),
            },
            if s.cfg.mic_enabled { t!("Мик. Вкл", "Mic ON", tr: "Mik Açık") } else { t!("Мик. Выкл", "Mic OFF", tr: "Mik Kapalı") }
        );
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(164, 164, 180));
        DrawTextW(dc, crate::wide(&sum).as_ptr(), -1, &mut r_dpi(22, 616, 380, 652, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        let (cta_r, cta_h) = push(&mut hits, r_dpi(W_LOGICAL - 210, 612, W_LOGICAL - 20, 654, dpi), Hit::StartStop);
        let cta_col = if rec_on {
            if cta_h { rgb(235, 75, 65) } else { rgb(200, 48, 42) }
        } else if cta_h {
            rgb(255, 86, 76)
        } else {
            rgb(225, 52, 44)
        };
        draw_pill(
            dc,
            cta_r,
            if rec_on { t!("■ Остановить запись", "■ Stop Recording", tr: "■ Kaydı Durdur") } else { t!("● Начать запись", "● Start Recording", tr: "● Kaydı Başlat") },
            true,
            cta_h,
            px(12, dpi),
            f_title,
            cta_col,
        );

        s.hits = hits;
        for f in [f_title, f_sec, f_txt, f_sm, f_ico] {
            DeleteObject(f);
        }
    });

    BitBlt(wdc, 0, 0, c.right, c.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    EndPaint(hw, &ps);
}

unsafe fn popup_pick(hw: HWND, rc: RECT, items: &[String], current: usize) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let m = CreatePopupMenu();
    if m.is_null() {
        return None;
    }
    for (i, txt) in items.iter().enumerate() {
        let flags = if i == current { MF_STRING | MF_CHECKED } else { MF_STRING };
        AppendMenuW(m, flags, i + 1, crate::wide(txt).as_ptr());
    }
    let mut pt = POINT { x: rc.left, y: rc.bottom };
    ClientToScreen(hw, &mut pt);
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, pt.x, pt.y, 0, hw, null());
    DestroyMenu(m);
    (cmd > 0).then(|| (cmd - 1) as usize)
}

unsafe fn pick_folder(hw: HWND, current: &PathBuf) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SIGDN_FILESYSPATH};
    let dlg: IFileOpenDialog = windows::Win32::System::Com::CoCreateInstance(&FileOpenDialog, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER).ok()?;
    let opts = dlg.GetOptions().unwrap_or_default();
    let _ = dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
    let _ = dlg.SetTitle(windows::core::PCWSTR(crate::wide(t!("Папка для записей", "Recordings folder", tr: "Kayıt Klasörü Seç")).as_ptr()));
    let _ = dlg.Show(Some(windows::Win32::Foundation::HWND(hw as _)));
    let item: IShellItem = dlg.GetResult().ok()?;
    let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = p.to_string().ok()?;
    windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
    let pb = PathBuf::from(path);
    if pb.as_os_str().is_empty() { Some(current.clone()) } else { Some(pb) }
}

unsafe fn hit_test(x: i32, y: i32) -> Option<(RECT, Hit)> {
    ST.with_borrow(|slot| {
        slot.as_ref()?.hits.iter().copied().rev().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    })
}

unsafe fn set_slider(x: i32, drag: u8) {
    ST.with_borrow_mut(|slot| {
        let Some(s) = slot.as_mut() else { return };
        let want = if drag == 1 { Hit::AppVolSlide } else { Hit::MicVolSlide };
        if let Some((r, _)) = s.hits.iter().copied().find(|(_, h)| *h == want) {
            let frac = ((x - r.left) as f32 / (r.right - r.left).max(1) as f32).clamp(0.0, 1.0);
            if drag == 1 {
                let v = (frac * 150.0).round() as u32;
                s.cfg.app_volume_pct = v;
                s.live.app_gain_pct.store(v, Relaxed);
            } else {
                let v = (frac * 200.0).round() as u32;
                s.cfg.mic_volume_pct = v;
                s.live.mic_gain_pct.store(v, Relaxed);
            }
            s.cfg.save();
        }
    });
}

unsafe extern "system" fn studio_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        msg if msg == rustdows_common::fg::WM_FORCE => {
            rustdows_common::fg::take_foreground(hw);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_PAINT => paint_studio(hw),
        WM_TIMER if wp == VU_TIMER => {
            InvalidateRect(hw, null(), 0);
        }
        WM_NCHITTEST => {
            let mut w: RECT = zeroed();
            GetWindowRect(hw, &mut w);
            let (x, y) = ((lp & 0xffff) as i16 as i32 - w.left, (lp >> 16 & 0xffff) as i16 as i32 - w.top);
            let dpi = ST.with_borrow(|s| s.as_ref().map_or(96, |st| st.dpi));
            if y < px(58, dpi) && hit_test(x, y).is_none() {
                return HTCAPTION as LRESULT;
            }
            return HTCLIENT as LRESULT;
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            let drag = ST.with_borrow(|s| s.as_ref().map_or(0, |st| st.drag));
            if drag != 0 {
                set_slider(x, drag);
                InvalidateRect(hw, null(), 0);
                return 0;
            }
            let h = hit_test(x, y).map(|x| x.1);
            let changed = ST.with_borrow_mut(|slot| {
                let Some(s) = slot.as_mut() else { return false };
                if s.hover != h {
                    s.hover = h;
                    true
                } else {
                    false
                }
            });
            if changed {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            let Some((rc, hit)) = hit_test(x, y) else { return 0 };
            let mut start_args = None;
            let mut close_now = false;
            let mut region_now = false;
            ST.with_borrow_mut(|slot| {
                let Some(s) = slot.as_mut() else { return };
                match hit {
                    Hit::Close => close_now = true,
                    Hit::Mode(m) => {
                        s.cfg.mode = m;
                        s.cfg.save();
                        restart_probe(s);
                    }
                    Hit::WinRefresh => {
                        s.windows = audio::list_audio_target_apps();
                        s.mics = audio_devices(true);
                        s.monitors = list_monitors();
                        s.selected_win = 0;
                        restart_probe(s);
                    }
                    Hit::WinPick => {
                        let names: Vec<String> = s.windows.iter().map(|w| format!("{}  ({})", w.title, w.exe)).collect();
                        if let Some(i) = popup_pick(hw, rc, &names, s.selected_win) {
                            s.selected_win = i;
                            restart_probe(s);
                        }
                    }
                    Hit::MonPick => {
                        let names: Vec<String> = s.monitors.iter().map(|m| m.label.clone()).collect();
                        if let Some(i) = popup_pick(hw, rc, &names, s.cfg.monitor_idx) {
                            s.cfg.monitor_idx = i;
                            s.cfg.save();
                        }
                    }
                    Hit::Fps(fc) => {
                        s.cfg.fps = fc;
                        s.cfg.save();
                    }
                    Hit::Quality(q) => {
                        s.cfg.quality = q;
                        s.cfg.save();
                    }
                    Hit::Codec(c) => {
                        s.cfg.codec = c;
                        s.cfg.save();
                    }
                    Hit::AppAudio(am) => {
                        s.cfg.app_audio = am;
                        s.cfg.save();
                        restart_probe(s);
                    }
                    Hit::AudioAppPick => {
                        let mut names = vec![t!("Авто (окно записи)", "Auto (recorded window)", tr: "Otomatik (kayıt penceresi)").to_string()];
                        names.extend(s.windows.iter().map(|w| format!("{} — {} (PID {})", w.exe, w.title, w.pid)));
                        if let Some(i) = popup_pick(hw, rc, &names, s.selected_audio_app) {
                            s.selected_audio_app = i;
                            restart_probe(s);
                        }
                    }
                    Hit::AppVolSlide => {
                        s.drag = 1;
                        SetCapture(hw);
                    }
                    Hit::MicToggle => {
                        s.cfg.mic_enabled = !s.cfg.mic_enabled;
                        s.cfg.save();
                        restart_probe(s);
                    }
                    Hit::MicPick => {
                        let names: Vec<String> = s.mics.iter().map(|d| d.name.clone()).collect();
                        let cur = s.mics.iter().position(|d| d.id == s.cfg.mic_device_id).unwrap_or(0);
                        if let Some(i) = popup_pick(hw, rc, &names, cur) {
                            s.cfg.mic_device_id = s.mics[i].id.clone();
                            s.cfg.save();
                            restart_probe(s);
                        }
                    }
                    Hit::MicVolSlide => {
                        s.drag = 2;
                        SetCapture(hw);
                    }
                    Hit::NoiseGate(g) => {
                        s.cfg.noise_gate = g;
                        s.cfg.save();
                    }
                    Hit::SeparateWav => {
                        s.cfg.separate_mic_wav = !s.cfg.separate_mic_wav;
                        s.cfg.save();
                    }
                    Hit::Cursor => {
                        s.cfg.show_cursor = !s.cfg.show_cursor;
                        s.cfg.save();
                    }
                    Hit::ClickRing => {
                        s.cfg.click_highlight = !s.cfg.click_highlight;
                        s.cfg.save();
                    }
                    Hit::HideBorder => {
                        s.cfg.hide_yellow_border = !s.cfg.hide_yellow_border;
                        s.cfg.save();
                    }
                    Hit::HideHud => {
                        s.cfg.hide_hud_in_video = !s.cfg.hide_hud_in_video;
                        s.cfg.save();
                        SetWindowDisplayAffinity(hw, if s.cfg.hide_hud_in_video && super::running() { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
                    }
                    Hit::Countdown(cd) => {
                        s.cfg.countdown = cd;
                        s.cfg.save();
                    }
                    Hit::DirPick => {
                        if let Some(p) = pick_folder(hw, &s.cfg.output_dir) {
                            s.cfg.output_dir = p;
                            s.cfg.save();
                        }
                    }
                    Hit::DirOpen => {
                        let _ = std::fs::create_dir_all(&s.cfg.output_dir);
                        crate::open(&crate::wide(&s.cfg.output_dir.to_string_lossy()));
                    }
                    Hit::StartStop => {
                        if super::running() {
                            super::stop();
                        } else if s.cfg.mode == CaptureMode::Region {
                            region_now = true;
                            close_now = true;
                        } else if s.cfg.mode == CaptureMode::Window {
                            if s.windows.get(s.selected_win).is_none() {
                                s.windows = audio::list_audio_target_apps();
                                s.selected_win = 0;
                            }
                            if let Some(w) = s.windows.get(s.selected_win).cloned() {
                                let wh = w.hwnd as HWND;
                                let mut wr: RECT = zeroed();
                                let got = windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute(
                                    wh,
                                    9, /* DWMWA_EXTENDED_FRAME_BOUNDS */
                                    &mut wr as *mut _ as *mut _,
                                    size_of::<RECT>() as u32,
                                );
                                if got != 0 || wr.right <= wr.left || wr.bottom <= wr.top {
                                    GetWindowRect(wh, &mut wr);
                                }
                                let hm = MonitorFromWindow(wh, MONITOR_DEFAULTTONEAREST) as isize;
                                if let Some(m) = s.monitors.iter().find(|m| m.hmon == hm).or_else(|| s.monitors.first()).cloned() {
                                    let win_rect = if wr.right > wr.left && wr.bottom > wr.top {
                                        plan::grow((wr.left, wr.top, wr.right, wr.bottom), m.rect)
                                    } else {
                                        m.rect
                                    };
                                    let audio_pid = audio_target_pid(s);
                                    let mut mon_win = m;
                                    mon_win.rect = win_rect;
                                    start_args = Some((s.cfg.clone(), Some(w.hwnd), audio_pid, Some(mon_win)));
                                    close_now = true;
                                }
                            }
                        } else {
                            let mon = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).cloned();
                            let audio_pid = audio_target_pid(s);
                            start_args = Some((s.cfg.clone(), None, audio_pid, mon));
                            close_now = true;
                        }
                    }
                }
            });
            let d = ST.with_borrow(|s| s.as_ref().map_or(0, |st| st.drag));
            if d != 0 {
                set_slider(x, d);
            }
            if close_now {
                DestroyWindow(hw);
                if region_now {
                    crate::clip::start(true);
                } else if let Some((cfg, target_hwnd, audio_pid, mon)) = start_args {
                    if let Some(m) = mon {
                        super::start_configured(cfg, target_hwnd, audio_pid, m.rect, m.hmon, m.hz);
                    }
                }
                return 0;
            }
            InvalidateRect(hw, null(), 0);
        }
        WM_LBUTTONUP => {
            let was_drag = ST.with_borrow_mut(|slot| {
                let Some(s) = slot.as_mut() else { return false };
                let d = s.drag != 0;
                s.drag = 0;
                d
            });
            if was_drag {
                ReleaseCapture();
            }
        }
        WM_KEYDOWN if wp as u16 == VK_ESCAPE => {
            DestroyWindow(hw);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hw, msg, wp, lp),
    }
    0
}
