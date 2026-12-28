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
    cell::{Cell, RefCell},
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::Duration,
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
    Minimize,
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

struct StudioResources {
    dpi: i32,
    f_title: HFONT,
    f_sec: HFONT,
    f_txt: HFONT,
    f_sm: HFONT,
    f_ico: HFONT,
    mem_dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    w: i32,
    h: i32,
}

impl StudioResources {
    unsafe fn new(wdc: HDC, dpi: i32, w: i32, h: i32) -> Self {
        let mem_dc = CreateCompatibleDC(wdc);
        let bmp = CreateCompatibleBitmap(wdc, w.max(1), h.max(1));
        let old_bmp = SelectObject(mem_dc, bmp);
        Self {
            dpi,
            f_title: font(dpi, 16, 700),
            f_sec: font(dpi, 12, 600),
            f_txt: font(dpi, 12, 500),
            f_sm: font(dpi, 11, 400),
            f_ico: ico(dpi, 13),
            mem_dc,
            bmp,
            old_bmp,
            w,
            h,
        }
    }
}

impl Drop for StudioResources {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_null() {
                if !self.old_bmp.is_null() {
                    SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.bmp.is_null() {
                    DeleteObject(self.bmp);
                }
                DeleteDC(self.mem_dc);
            }
            for f in [self.f_title, self.f_sec, self.f_txt, self.f_sm, self.f_ico] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
}

enum StudioAction {
    None,
    Minimize,
    Close,
    SetCapture(u8),
    SetAffinity(bool),
    PickWindow { rc: RECT, names: Vec<String>, current: usize },
    PickMonitor { rc: RECT, names: Vec<String>, current: usize },
    PickAudioApp { rc: RECT, names: Vec<String>, current: usize },
    PickMic { rc: RECT, names: Vec<String>, current: usize },
    PickDir { current: PathBuf },
    OpenDir { path: PathBuf },
    StartRegion { cfg: RecorderConfig, audio_pid: u32 },
    StartRecording {
        cfg: RecorderConfig,
        target_hwnd: Option<isize>,
        audio_pid: u32,
        rect: plan::Rt,
        hmon: isize,
        hz: u32,
    },
    StopRecording,
}

enum PickerResult {
    Window(usize),
    Monitor(usize),
    AudioApp(usize),
    Mic(usize),
    Dir(PathBuf),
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
    probe_done: Arc<AtomicBool>,
    hits: Vec<(RECT, Hit)>,
    hover: Option<Hit>,
    drag: u8, // 0 none, 1 app vol, 2 mic vol
    last_vu: (u32, u32, bool),
    res: Option<StudioResources>,
}

thread_local! {
    static ST: RefCell<Option<StudioState>> = const { RefCell::new(None) };
    static MODAL_OPEN: Cell<bool> = const { Cell::new(false) };
}

fn try_with_st<R>(f: impl FnOnce(&StudioState) -> R) -> Option<R> {
    ST.with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(f)))
}

fn try_with_st_mut<R>(f: impl FnOnce(&mut StudioState) -> R) -> Option<R> {
    ST.with(|cell| cell.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn vu_changed(last: &mut (u32, u32, bool), cur: (u32, u32, bool)) -> bool {
    if *last == cur {
        false
    } else {
        *last = cur;
        true
    }
}

pub(crate) fn is_open_local() -> bool {
    OPEN.load(Relaxed)
}

pub(crate) fn open_studio_local() {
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
        super::ipc::notify_host_idle();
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

/// Non-blocking probe restart: signals the previous probe to exit and advances the generation token
/// so the UI thread never stalls waiting on WASAPI activation.
fn restart_probe(s: &mut StudioState) {
    s.probe_stop.store(true, Relaxed);
    let my_gen = s.live.begin_probe();
    if super::running() {
        s.probe_done = Arc::new(AtomicBool::new(true));
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    s.probe_stop = stop.clone();
    s.probe_done = done.clone();
    let live = s.live.clone();
    let app_mode = s.cfg.app_audio;
    let target_pid = audio_target_pid(s);
    let mic_on = s.cfg.mic_enabled;
    let mic_id = s.cfg.mic_device_id.clone();
    thread::spawn(move || {
        unsafe { audio::probe_vu_tick(app_mode, target_pid, mic_on, &mic_id, &live, &stop, my_gen) };
        done.store(true, Relaxed);
    });
}

/// Signals the live VU probe to stop and gives it a bounded window (<=250 ms) to release WASAPI
/// loopback/mic handles cleanly before active recording opens the same endpoints.
fn stop_probe_and_wait() {
    let done = try_with_st_mut(|s| {
        s.probe_stop.store(true, Relaxed);
        let _ = s.live.begin_probe();
        s.probe_done.clone()
    });
    if let Some(done) = done {
        for _ in 0..25 {
            if done.load(Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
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
    let _com = crate::ComGuard::sta();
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
        probe_done: Arc::new(AtomicBool::new(true)),
        hits: Vec::new(),
        hover: None,
        drag: 0,
        last_vu: (u32::MAX, u32::MAX, false),
        res: None,
    };
    restart_probe(&mut st);
    ST.set(Some(st));

    let hi = GetModuleHandleW(null());
    let cls = crate::wide("RustdowsRecStudio");
    let h_ico_big = LoadImageW(hi, std::ptr::without_provenance::<u16>(1), IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED) as HICON;
    let h_ico_sm = LoadImageW(hi, std::ptr::without_provenance::<u16>(1), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED) as HICON;
    let mut wc: WNDCLASSEXW = zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(studio_proc);
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.hIcon = h_ico_big;
    wc.hIconSm = if h_ico_sm.is_null() { h_ico_big } else { h_ico_sm };
    wc.lpszClassName = cls.as_ptr();
    RegisterClassExW(&wc);

    let (w, h) = (px(W_LOGICAL, dpi), px(H_LOGICAL, dpi));
    let x = (mi.rcWork.left + mi.rcWork.right - w) / 2;
    let y = (mi.rcWork.top + mi.rcWork.bottom - h) / 2;
    let hw = CreateWindowExW(
        WS_EX_APPWINDOW,
        cls.as_ptr(),
        crate::wide("Rustdows Studio").as_ptr(),
        WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_VISIBLE,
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
    if !h_ico_big.is_null() {
        SendMessageW(hw, WM_SETICON, ICON_BIG as usize, h_ico_big as isize);
    }
    if !h_ico_sm.is_null() {
        SendMessageW(hw, WM_SETICON, ICON_SMALL as usize, h_ico_sm as isize);
    }
    let dark: i32 = 1;
    let round: i32 = 2; // DWMWCP_ROUND
    let border: u32 = rgb(58, 58, 66);
    DwmSetWindowAttribute(hw, 20, &dark as *const _ as *const _, 4);
    DwmSetWindowAttribute(hw, 33, &round as *const _ as *const _, 4);
    DwmSetWindowAttribute(hw, 34, &border as *const _ as *const _, 4);
    if try_with_st(|st| st.cfg.hide_hud_in_video).unwrap_or(false) && super::running() {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE);
    }
    crate::force_fg(hw);
    SetTimer(hw, VU_TIMER, 40, None);

    let mut m: MSG = zeroed();
    while rustdows_common::msg::next(&mut m) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    if let Some(s) = ST.take() {
        s.probe_stop.store(true, Relaxed);
        let _ = s.live.begin_probe();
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
    crate::fill_round(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, rad as f32, bg, 1.0);
    SelectObject(dc, f);
    SetTextColor(dc, if active { rgb(255, 255, 255) } else { rgb(218, 218, 226) });
    let mut tr = rc;
    DrawTextW(dc, crate::wide(label).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

unsafe fn draw_card(dc: HDC, rc: RECT, dpi: i32) {
    crate::fill_round(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, px(12, dpi) as f32, rgb(30, 30, 36), 1.0);
}

unsafe fn draw_vu(dc: HDC, rc: RECT, peak_0_1000: u32, dpi: i32) {
    let h = (rc.bottom - rc.top) as f32;
    let w = (rc.right - rc.left) as f32;
    crate::fill_round(dc, rc.left as f32, rc.top as f32, w, h, h * 0.5, rgb(44, 44, 52), 1.0);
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
        crate::fill_round(dc, rc.left as f32, rc.top as f32, fw, h, h * 0.5, col, 1.0);
    }
}

unsafe fn draw_slider(dc: HDC, rc: RECT, frac: f32, accent: u32) {
    let cy = (rc.top + rc.bottom) as f32 * 0.5;
    let th = 6.0f32;
    let w = (rc.right - rc.left) as f32;
    crate::fill_round(dc, rc.left as f32, cy - th * 0.5, w, th, th * 0.5, rgb(52, 52, 62), 1.0);
    let fw = (w * frac.clamp(0.0, 1.0)).max(th);
    crate::fill_round(dc, rc.left as f32, cy - th * 0.5, fw, th, th * 0.5, accent, 1.0);
    let kd = 14.0f32;
    let kx = (rc.left as f32 + w * frac.clamp(0.0, 1.0) - kd * 0.5).clamp(rc.left as f32, rc.right as f32 - kd);
    crate::fill_round(dc, kx, cy - kd * 0.5, kd, kd, kd * 0.5, rgb(255, 255, 255), 1.0);
}

unsafe fn paint_studio(hw: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(hw, &mut ps);
    let mut c: RECT = zeroed();
    GetClientRect(hw, &mut c);
    let (cw, ch) = (c.right.max(1), c.bottom.max(1));

    try_with_st_mut(|s| {
        let dpi = s.dpi;
        let rebuild = s.res.as_ref().is_none_or(|r| r.dpi != dpi || r.w != cw || r.h != ch);
        if rebuild {
            s.res = Some(StudioResources::new(wdc, dpi, cw, ch));
        }
        let Some(r) = s.res.as_ref() else { return };
        let (dc, f_title, f_sec, f_txt, f_sm, f_ico) = (r.mem_dc, r.f_title, r.f_sec, r.f_txt, r.f_sm, r.f_ico);

        let bg = CreateSolidBrush(rgb(20, 20, 24));
        FillRect(dc, &c, bg);
        DeleteObject(bg);
        SetBkMode(dc, TRANSPARENT as i32);

        let accent = pal().accent;
        let mut hits = Vec::with_capacity(32);
        let hov = s.hover;
        let push = |hits: &mut Vec<(RECT, Hit)>, rc: RECT, h: Hit| {
            hits.push((rc, h));
            (rc, hov == Some(h))
        };

        // Header
        let dot = px(11, dpi) as f32;
        crate::fill_round(dc, px(22, dpi) as f32, px(23, dpi) as f32, dot, dot, dot * 0.5, rgb(255, 69, 58), 1.0);
        SelectObject(dc, f_title);
        SetTextColor(dc, rgb(245, 245, 248));
        DrawTextW(dc, crate::wide("Rustdows Studio").as_ptr(), -1, &mut r_dpi(42, 14, 480, 38, dpi), DT_SINGLELINE | DT_VCENTER);
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(156, 156, 170));
        DrawTextW(dc, crate::wide(t!("Чистый Rust · Аппаратный HEVC/H.264 · Без NVIDIA", "Pure Rust · Hardware HEVC/H.264 · Zero NVIDIA", tr: "Saf Rust · Donanım HEVC/H.264 · Sıfır NVIDIA · Alt-Tab Uyumlu", tw: "純 Rust · 硬體 HEVC/H.264 · 免 NVIDIA")).as_ptr(), -1, &mut r_dpi(42, 36, 510, 54, dpi), DT_SINGLELINE | DT_VCENTER);
        let (min_r, min_h) = push(&mut hits, r_dpi(W_LOGICAL - 84, 16, W_LOGICAL - 54, 46, dpi), Hit::Minimize);
        draw_pill(dc, min_r, "\u{E921}", false, min_h, px(8, dpi), f_ico, accent);
        let (close_r, close_h) = push(&mut hits, r_dpi(W_LOGICAL - 48, 16, W_LOGICAL - 18, 46, dpi), Hit::Close);
        draw_pill(dc, close_r, "\u{E8BB}", false, close_h, px(8, dpi), f_ico, accent);

        // Card 1: Source
        draw_card(dc, r_dpi(18, 64, W_LOGICAL - 18, 162, dpi), dpi);
        SelectObject(dc, f_sec);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Источник записи", "Capture source", tr: "Kayıt Kaynağı", tw: "擷取來源")).as_ptr(), -1, &mut r_dpi(32, 72, 300, 92, dpi), DT_SINGLELINE | DT_VCENTER);

        let mw = (W_LOGICAL - 64 - 16) / 3;
        for (i, (m, lbl)) in [
            (CaptureMode::Window, t!("Окно программы", "App window", tr: "Uygulama Penceresi", tw: "應用程式視窗")),
            (CaptureMode::Monitor, t!("Весь экран", "Full monitor", tr: "Tam Ekran", tw: "整個螢幕")),
            (CaptureMode::Region, t!("Область", "Region", tr: "Özel Bölge", tw: "自訂區域")),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (mw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 96, x + mw, 124, dpi), Hit::Mode(m));
            draw_pill(dc, rc, lbl, s.cfg.mode == m, h, px(8, dpi), f_txt, accent);
        }

        match s.cfg.mode {
            CaptureMode::Window => {
        let wlabel = s.windows.get(s.selected_win).map(|w| if w.is_iconic { format!("{}  ({}) [Alt-Tab]", w.title, w.exe) } else { format!("{}  ({})", w.title, w.exe) }).unwrap_or_else(|| t!("Нет открытых окон", "No open windows", tr: "Açık pencere yok", tw: "沒有開啟的視窗").into());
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
                DrawTextW(dc, crate::wide(t!("После нажатия «Начать» выберите область экрана мышью.", "Click Start Recording to draw a custom capture region.", tr: "Kaydı Başlat'a basınca ekrandan istediğin bölgeyi seçeceksin.", tw: "點擊開始錄製後拖曳選取螢幕區域。")).as_ptr(), -1, &mut r_dpi(34, 130, W_LOGICAL - 34, 154, dpi), DT_SINGLELINE | DT_VCENTER);
            }
        }

        // Card 2: Video FPS, Quality, Codec
        draw_card(dc, r_dpi(18, 172, W_LOGICAL - 18, 286, dpi), dpi);
        let mon_hz = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map_or(60, |m| m.hz);
        let resolved_fps = s.cfg.fps.resolve(mon_hz);
        let (rw, rh) = if s.cfg.mode == CaptureMode::Window && let Some(w) = s.windows.get(s.selected_win) {
            let mut wr: RECT = zeroed();
            let got = GetWindowRect(w.hwnd as HWND, &mut wr);
            let hm = MonitorFromWindow(w.hwnd as HWND, MONITOR_DEFAULTTONEAREST) as isize;
            let mon = s.monitors.iter().find(|m| m.hmon == hm).or_else(|| s.monitors.first());
            let mon_sz = mon.map_or((1920, 1080), |m| (m.rect.2 - m.rect.0, m.rect.3 - m.rect.1));
            let item_sz = if got != 0 { (wr.right - wr.left, wr.bottom - wr.top) } else { (0, 0) };
            let zoomed = IsZoomed(w.hwnd as HWND) != 0;
            plan::resolve_window_canvas(item_sz, mon_sz, w.is_iconic, zoomed)
        } else {
            s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map_or((1920, 1080), |m| (m.rect.2 - m.rect.0, m.rect.3 - m.rect.1))
        };
        let est_bps = plan::bitrate_for(rw, rh, resolved_fps, s.cfg.quality, s.cfg.codec);

        SelectObject(dc, f_sec);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Видео и частота кадров", "Video & Frame Rate", tr: "Görüntü & FPS Kalitesi", tw: "視訊與影格率")).as_ptr(), -1, &mut r_dpi(32, 180, 320, 200, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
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
            (QualityPreset::ScreenIdentical, t!("Как на экране", "Screen-identical", tr: "Ekranla Birebir", tw: "與螢幕相同")),
            (QualityPreset::High, t!("Высокое", "High", tr: "Yüksek", tw: "高")),
            (QualityPreset::Balanced, t!("Баланс", "Balanced", tr: "Dengeli", tw: "平衡")),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (mw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 236, x + mw, 260, dpi), Hit::Quality(q));
            draw_pill(dc, rc, lbl, s.cfg.quality == q, h, px(7, dpi), f_sm, accent);
        }

        let cw = (W_LOGICAL - 64 - 8) / 2;
        for (i, (co, lbl)) in [
            (VideoCodec::AutoHevc, t!("Аппаратный HEVC (Авто)", "Auto Hardware HEVC", tr: "Otomatik Donanım (HEVC)", tw: "自動硬體 HEVC")),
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
        DrawTextW(dc, crate::wide(t!("Звук программы и микрофон", "App Audio & Microphone", tr: "Program Sesi & Opsiyonel Mikrofon", tw: "應用程式音訊與麥克風")).as_ptr(), -1, &mut r_dpi(32, 304, 420, 324, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);

        for (i, (am, lbl)) in [
            (AppAudioMode::TargetAppOnly, t!("Только эта программа", "Target app only", tr: "Sadece Seçili Program", tw: "僅目標程式")),
            (AppAudioMode::FullSystem, t!("Вся система", "Full system", tr: "Tüm Sistem Sesi", tw: "系統音訊")),
            (AppAudioMode::Muted, t!("Без звука", "Muted", tr: "Sessiz", tw: "靜音")),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (mw + 8);
            let (rc, h) = push(&mut hits, r_dpi(x, 328, x + mw, 354, dpi), Hit::AppAudio(am));
            draw_pill(dc, rc, lbl, s.cfg.app_audio == am, h, px(7, dpi), f_sm, accent);
        }

        if s.cfg.app_audio == AppAudioMode::TargetAppOnly {
            let audio_label = if s.selected_audio_app == 0 && s.cfg.mode == CaptureMode::Window {
                s.windows.get(s.selected_win).map(|w| format!("{} (PID {})", w.exe, w.pid)).unwrap_or_else(|| t!("Авто (окно записи)", "Auto (recorded window)", tr: "Otomatik (kayıt penceresi)", tw: "自動（錄製視窗）").into())
            } else if s.selected_audio_app > 0 {
                s.windows.get(s.selected_audio_app - 1).map(|w| format!("{} — {} (PID {})", w.exe, w.title, w.pid)).unwrap_or_default()
            } else {
                s.windows.first().map(|w| format!("{} (PID {})", w.exe, w.pid)).unwrap_or_else(|| t!("Выберите программу", "Select app", tr: "Program seç", tw: "選擇程式").into())
            };
            let (rc, h) = push(&mut hits, r_dpi(32, 360, W_LOGICAL - 32, 382, dpi), Hit::AudioAppPick);
            draw_pill(dc, rc, &format!("{}  {}", t!("Звук:", "Audio:", tr: "Ses Kaynağı:", tw: "音訊："), audio_label), false, h, px(6, dpi), f_sm, accent);
        }

        // App volume slider + VU bar
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(198, 198, 210));
        let av = s.live.app_gain_pct.load(Relaxed);
        DrawTextW(dc, crate::wide(&format!("{} {}%", t!("Громкость", "Vol", tr: "Program", tw: "音量"), av)).as_ptr(), -1, &mut r_dpi(32, 388, 128, 408, dpi), DT_SINGLELINE | DT_VCENTER);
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
            if mic_on { t!("Микрофон: Вкл", "Mic: ON", tr: "Mikrofon: Açık", tw: "麥克風：開") } else { t!("Микрофон: Выкл", "Mic: OFF", tr: "Mikrofon: Kapalı", tw: "麥克風：關") },
            mic_on,
            mt_h,
            px(7, dpi),
            f_sm,
            rgb(48, 180, 82),
        );
        if mic_on {
            let mname = if s.cfg.mic_device_id.is_empty() {
                s.mics.iter().find(|d| d.default).map(|d| d.name.as_str()).unwrap_or(t!("По умолчанию", "Default mic", tr: "Varsayılan mikrofon", tw: "預設麥克風"))
            } else {
                s.mics.iter().find(|d| d.id == s.cfg.mic_device_id).map(|d| d.name.as_str()).unwrap_or(t!("По умолчанию", "Default mic", tr: "Varsayılan mikrofon", tw: "預設麥克風"))
            };
            let (md_r, md_h) = push(&mut hits, r_dpi(192, 422, W_LOGICAL - 32, 448, dpi), Hit::MicPick);
            draw_pill(dc, md_r, mname, false, md_h, px(7, dpi), f_sm, accent);

            let mv = s.live.mic_gain_pct.load(Relaxed);
            SelectObject(dc, f_sm);
            SetTextColor(dc, rgb(198, 198, 210));
            DrawTextW(dc, crate::wide(&format!("{} {}%", t!("Мик.", "Mic", tr: "Mikrofon", tw: "麥克風"), mv)).as_ptr(), -1, &mut r_dpi(32, 452, 128, 470, dpi), DT_SINGLELINE | DT_VCENTER);
            let (mv_r, _) = push(&mut hits, r_dpi(132, 452, 360, 470, dpi), Hit::MicVolSlide);
            draw_slider(dc, mv_r, mv as f32 / 200.0, rgb(48, 209, 88));
            draw_vu(dc, r_dpi(372, 457, W_LOGICAL - 32, 465, dpi), s.live.mic_peak_vu.load(Relaxed), dpi);

            // Noise gate & separate WAV stem
            let gx = 32;
            for (i, (ng, lbl)) in [
                (NoiseGate::Off, t!("Шум: Выкл", "Gate: Off", tr: "Kapı: Yok", tw: "降噪：關")),
                (NoiseGate::Low, t!("Низк.", "Low", tr: "Düşük", tw: "低")),
                (NoiseGate::Medium, t!("Средн.", "Med", tr: "Orta", tw: "中")),
            ].into_iter().enumerate() {
                let (gr, gh) = push(&mut hits, r_dpi(gx + i as i32 * 88, 472, gx + i as i32 * 88 + 82, 490, dpi), Hit::NoiseGate(ng));
                draw_pill(dc, gr, lbl, s.cfg.noise_gate == ng, gh, px(6, dpi), f_sm, rgb(64, 96, 170));
            }
            let (wr, wh) = push(&mut hits, r_dpi(W_LOGICAL - 220, 472, W_LOGICAL - 32, 490, dpi), Hit::SeparateWav);
            draw_pill(dc, wr, t!("Отдельный .mic.wav", "Separate .mic.wav", tr: "Ayrı .mic.wav Ses İzi", tw: "獨立 .mic.wav 音軌"), s.cfg.separate_mic_wav, wh, px(6, dpi), f_sm, rgb(64, 96, 170));
        } else {
            SelectObject(dc, f_sm);
            SetTextColor(dc, rgb(142, 142, 156));
            DrawTextW(dc, crate::wide(t!("Микрофон не открывается, пока вы его не включите.", "Microphone is never opened while disabled.", tr: "Kapalıyken mikrofon aygıtı hiç açılmaz (gizlilik koruması).", tw: "關閉時不會開啟麥克風（隱私保護）。")).as_ptr(), -1, &mut r_dpi(196, 422, W_LOGICAL - 32, 448, dpi), DT_SINGLELINE | DT_VCENTER);
        }

        // Card 4: Options & Output folder
        draw_card(dc, r_dpi(18, 504, W_LOGICAL - 18, 600, dpi), dpi);
        let tw = (W_LOGICAL - 64 - 18) / 4;
        for (i, (on, lbl, hit)) in [
            (s.cfg.show_cursor, t!("Курсор", "Cursor", tr: "Fare İmleci", tw: "游標"), Hit::Cursor),
            (s.cfg.click_highlight, t!("Клики", "Click ring", tr: "Tık Halkası", tw: "點擊光環"), Hit::ClickRing),
            (s.cfg.hide_yellow_border, t!("Без рамки", "No border", tr: "Kenarlık Gizle", tw: "隱藏邊框"), Hit::HideBorder),
            (s.cfg.hide_hud_in_video, t!("Скрыть HUD", "Hide HUD", tr: "HUD Gizle", tw: "隱藏 HUD"), Hit::HideHud),
        ].into_iter().enumerate() {
            let x = 32 + i as i32 * (tw + 6);
            let (rc, h) = push(&mut hits, r_dpi(x, 514, x + tw, 538, dpi), hit);
            draw_pill(dc, rc, lbl, on, h, px(7, dpi), f_sm, accent);
        }
        SelectObject(dc, f_sm);
        SetTextColor(dc, rgb(176, 176, 190));
        DrawTextW(dc, crate::wide(t!("Отсчёт:", "Countdown:", tr: "Geri Sayım:", tw: "倒數：")).as_ptr(), -1, &mut r_dpi(32, 544, 118, 566, dpi), DT_SINGLELINE | DT_VCENTER);
        for (i, (cd, lbl)) in [
            (Countdown::Off, t!("Нет", "Off", tr: "Yok", tw: "關閉")),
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
        draw_pill(dc, dp_r, t!("Папка", "Browse", tr: "Seç", tw: "瀏覽"), false, dp_h, px(6, dpi), f_sm, accent);
        let (do_r, do_h) = push(&mut hits, r_dpi(W_LOGICAL - 86, 572, W_LOGICAL - 32, 594, dpi), Hit::DirOpen);
        draw_pill(dc, do_r, t!("Откр.", "Open", tr: "Aç", tw: "開啟"), false, do_h, px(6, dpi), f_sm, accent);

        // Footer CTA
        let rec_on = super::running();
        let sum = format!(
            "{rw}×{rh} · {resolved_fps} FPS · {} · {}",
            match s.cfg.app_audio {
                AppAudioMode::TargetAppOnly => t!("Только программа", "App audio", tr: "Program Sesi", tw: "程式音訊"),
                AppAudioMode::FullSystem => t!("Система", "System", tr: "Sistem Sesi", tw: "系統音訊"),
                AppAudioMode::Muted => t!("Без звука", "No audio", tr: "Sessiz", tw: "靜音"),
            },
            if s.cfg.mic_enabled { t!("Мик. Вкл", "Mic ON", tr: "Mik Açık", tw: "麥克風開") } else { t!("Мик. Выкл", "Mic OFF", tr: "Mik Kapalı", tw: "麥克風關") }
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
            if rec_on { t!("■ Остановить запись", "■ Stop Recording", tr: "■ Kaydı Durdur", tw: "■ 停止錄製") } else { t!("● Начать запись", "● Start Recording", tr: "● Kaydı Başlat", tw: "● 開始錄製") },
            true,
            cta_h,
            px(12, dpi),
            f_title,
            cta_col,
        );

        s.hits = hits;
        s.last_vu = (s.live.app_peak_vu.load(Relaxed), s.live.mic_peak_vu.load(Relaxed), super::running());
        BitBlt(wdc, 0, 0, c.right, c.bottom, dc, 0, 0, SRCCOPY);
    });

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
    let _ = dlg.SetTitle(windows::core::PCWSTR(crate::wide(t!("Папка для записей", "Recordings folder", tr: "Kayıt Klasörü Seç", tw: "錄影資料夾")).as_ptr()));
    let _ = dlg.Show(Some(windows::Win32::Foundation::HWND(hw as _)));
    let item: IShellItem = dlg.GetResult().ok()?;
    let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = p.to_string().ok()?;
    windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
    let pb = PathBuf::from(path);
    if pb.as_os_str().is_empty() { Some(current.clone()) } else { Some(pb) }
}

unsafe fn hit_test(x: i32, y: i32) -> Option<(RECT, Hit)> {
    try_with_st(|s| {
        s.hits.iter().copied().rev().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    })
    .flatten()
}

unsafe fn set_slider(x: i32, drag: u8) {
    try_with_st_mut(|s| {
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

/// Phase A of click dispatch: updates pure state under `ST` borrow and returns any Win32/modal action
/// to run AFTER the `RefCell` borrow has been dropped (prevents re-entrant `RefCell` borrow panics).
unsafe fn prepare_click_action(rc: RECT, hit: Hit) -> StudioAction {
    try_with_st_mut(|s| match hit {
        Hit::Minimize => StudioAction::Minimize,
        Hit::Close => StudioAction::Close,
        Hit::Mode(m) => {
            s.cfg.mode = m;
            s.cfg.save();
            restart_probe(s);
            StudioAction::None
        }
        Hit::WinRefresh => {
            s.windows = audio::list_audio_target_apps();
            s.mics = audio_devices(true);
            s.monitors = list_monitors();
            s.selected_win = 0;
            restart_probe(s);
            StudioAction::None
        }
        Hit::WinPick => {
            let names: Vec<String> = s.windows.iter().map(|w| if w.is_iconic { format!("{}  ({}) [Alt-Tab]", w.title, w.exe) } else { format!("{}  ({})", w.title, w.exe) }).collect();
            StudioAction::PickWindow { rc, names, current: s.selected_win }
        }
        Hit::MonPick => {
            let names: Vec<String> = s.monitors.iter().map(|m| m.label.clone()).collect();
            StudioAction::PickMonitor { rc, names, current: s.cfg.monitor_idx }
        }
        Hit::Fps(fc) => {
            s.cfg.fps = fc;
            s.cfg.save();
            StudioAction::None
        }
        Hit::Quality(q) => {
            s.cfg.quality = q;
            s.cfg.save();
            StudioAction::None
        }
        Hit::Codec(c) => {
            s.cfg.codec = c;
            s.cfg.save();
            StudioAction::None
        }
        Hit::AppAudio(am) => {
            s.cfg.app_audio = am;
            s.cfg.save();
            restart_probe(s);
            StudioAction::None
        }
        Hit::AudioAppPick => {
            let mut names = vec![t!("Авто (окно записи)", "Auto (recorded window)", tr: "Otomatik (kayıt penceresi)", tw: "自動（錄製視窗）").to_string()];
            names.extend(s.windows.iter().map(|w| format!("{} — {} (PID {})", w.exe, w.title, w.pid)));
            StudioAction::PickAudioApp { rc, names, current: s.selected_audio_app }
        }
        Hit::AppVolSlide => {
            s.drag = 1;
            StudioAction::SetCapture(1)
        }
        Hit::MicToggle => {
            s.cfg.mic_enabled = !s.cfg.mic_enabled;
            s.cfg.save();
            restart_probe(s);
            StudioAction::None
        }
        Hit::MicPick => {
            let names: Vec<String> = s.mics.iter().map(|d| d.name.clone()).collect();
            let cur = s.mics.iter().position(|d| d.id == s.cfg.mic_device_id).unwrap_or(0);
            StudioAction::PickMic { rc, names, current: cur }
        }
        Hit::MicVolSlide => {
            s.drag = 2;
            StudioAction::SetCapture(2)
        }
        Hit::NoiseGate(g) => {
            s.cfg.noise_gate = g;
            s.cfg.save();
            StudioAction::None
        }
        Hit::SeparateWav => {
            s.cfg.separate_mic_wav = !s.cfg.separate_mic_wav;
            s.cfg.save();
            StudioAction::None
        }
        Hit::Cursor => {
            s.cfg.show_cursor = !s.cfg.show_cursor;
            s.cfg.save();
            StudioAction::None
        }
        Hit::ClickRing => {
            s.cfg.click_highlight = !s.cfg.click_highlight;
            s.cfg.save();
            StudioAction::None
        }
        Hit::HideBorder => {
            s.cfg.hide_yellow_border = !s.cfg.hide_yellow_border;
            s.cfg.save();
            StudioAction::None
        }
        Hit::HideHud => {
            s.cfg.hide_hud_in_video = !s.cfg.hide_hud_in_video;
            s.cfg.save();
            StudioAction::SetAffinity(s.cfg.hide_hud_in_video)
        }
        Hit::Countdown(cd) => {
            s.cfg.countdown = cd;
            s.cfg.save();
            StudioAction::None
        }
        Hit::DirPick => StudioAction::PickDir { current: s.cfg.output_dir.clone() },
        Hit::DirOpen => StudioAction::OpenDir { path: s.cfg.output_dir.clone() },
        Hit::StartStop => {
            if super::running() {
                StudioAction::StopRecording
            } else if s.cfg.mode == CaptureMode::Region {
                StudioAction::StartRegion { cfg: s.cfg.clone(), audio_pid: audio_target_pid(s) }
            } else if s.cfg.mode == CaptureMode::Window {
                if s.windows.get(s.selected_win).is_none() {
                    s.windows = audio::list_audio_target_apps();
                    s.selected_win = 0;
                }
                if let Some(w) = s.windows.get(s.selected_win).cloned() {
                    let wh = w.hwnd as HWND;
                    let hm = MonitorFromWindow(wh, MONITOR_DEFAULTTONEAREST) as isize;
                    if let Some(m) = s.monitors.iter().find(|m| m.hmon == hm).or_else(|| s.monitors.first()).cloned() {
                        let audio_pid = audio_target_pid(s);
                        // Always pass the host monitor's full native rect so Alt-Tabbed / minimized games record at full resolution.
                        return StudioAction::StartRecording {
                            cfg: s.cfg.clone(),
                            target_hwnd: Some(w.hwnd),
                            audio_pid,
                            rect: m.rect,
                            hmon: m.hmon,
                            hz: m.hz,
                        };
                    }
                }
                StudioAction::None
            } else if let Some(m) = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).cloned() {
                let audio_pid = audio_target_pid(s);
                StudioAction::StartRecording {
                    cfg: s.cfg.clone(),
                    target_hwnd: None,
                    audio_pid,
                    rect: m.rect,
                    hmon: m.hmon,
                    hz: m.hz,
                }
            } else {
                StudioAction::None
            }
        }
    })
    .unwrap_or(StudioAction::None)
}

/// Phase C of click dispatch: applies a modal picker's chosen result after modal exit.
fn apply_picker_result(res: PickerResult, allow_probe: bool) {
    try_with_st_mut(|s| match res {
        PickerResult::Window(i) if i < s.windows.len() => {
            s.selected_win = i;
            if allow_probe {
                restart_probe(s);
            }
        }
        PickerResult::Monitor(i) if i < s.monitors.len() => {
            s.cfg.monitor_idx = i;
            s.cfg.save();
        }
        PickerResult::AudioApp(i) if i <= s.windows.len() => {
            s.selected_audio_app = i;
            if allow_probe {
                restart_probe(s);
            }
        }
        PickerResult::Mic(i) if i < s.mics.len() => {
            s.cfg.mic_device_id = s.mics[i].id.clone();
            s.cfg.save();
            if allow_probe {
                restart_probe(s);
            }
        }
        PickerResult::Dir(p) => {
            s.cfg.output_dir = p;
            s.cfg.save();
        }
        _ => {}
    });
}

unsafe extern "system" fn studio_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        msg if msg == rustdows_common::fg::WM_FORCE => {
            rustdows_common::fg::take_foreground(hw);
            return 0;
        }
        WM_NCCALCSIZE if wp != 0 => return 0,
        WM_ERASEBKGND => return 1,
        WM_PAINT => paint_studio(hw),
        WM_TIMER if wp == VU_TIMER => {
            let dirty = try_with_st_mut(|s| {
                let cur = (s.live.app_peak_vu.load(Relaxed), s.live.mic_peak_vu.load(Relaxed), super::running());
                vu_changed(&mut s.last_vu, cur)
            })
            .unwrap_or(false);
            if dirty {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_NCHITTEST => {
            let mut w: RECT = zeroed();
            GetWindowRect(hw, &mut w);
            let (x, y) = ((lp & 0xffff) as i16 as i32 - w.left, (lp >> 16 & 0xffff) as i16 as i32 - w.top);
            let dpi = try_with_st(|st| st.dpi).unwrap_or(96);
            if y < px(58, dpi) && hit_test(x, y).is_none() {
                return HTCAPTION as LRESULT;
            }
            return HTCLIENT as LRESULT;
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            let drag = try_with_st(|st| st.drag).unwrap_or(0);
            if drag != 0 {
                set_slider(x, drag);
                InvalidateRect(hw, null(), 0);
                return 0;
            }
            let h = hit_test(x, y).map(|x| x.1);
            let changed = try_with_st_mut(|s| {
                if s.hover != h {
                    s.hover = h;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if changed {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            let Some((rc, hit)) = hit_test(x, y) else { return 0 };
            // Phase A: borrow ST briefly, produce deferred action, then DROP borrow before any Win32 modal call.
            let action = prepare_click_action(rc, hit);
            // Phase B: execute Win32/modal APIs with ZERO active RefCell borrow.
            match action {
                StudioAction::None => {}
                StudioAction::Minimize => {
                    ShowWindow(hw, SW_MINIMIZE);
                    return 0;
                }
                StudioAction::Close => {
                    DestroyWindow(hw);
                    return 0;
                }
                StudioAction::SetCapture(d) => {
                    SetCapture(hw);
                    set_slider(x, d);
                }
                StudioAction::SetAffinity(hide) => {
                    SetWindowDisplayAffinity(hw, if hide && super::running() { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
                }
                StudioAction::PickWindow { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(PickerResult::Window(i), true);
                        }
                    }
                }
                StudioAction::PickMonitor { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(PickerResult::Monitor(i), true);
                        }
                    }
                }
                StudioAction::PickAudioApp { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(PickerResult::AudioApp(i), true);
                        }
                    }
                }
                StudioAction::PickMic { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(PickerResult::Mic(i), true);
                        }
                    }
                }
                StudioAction::PickDir { current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = pick_folder(hw, &current);
                        MODAL_OPEN.set(false);
                        if let Some(p) = picked {
                            apply_picker_result(PickerResult::Dir(p), true);
                        }
                    }
                }
                StudioAction::OpenDir { path } => {
                    let _ = std::fs::create_dir_all(&path);
                    crate::open_path(&path);
                }
                StudioAction::StopRecording => {
                    super::stop_local();
                }
                StudioAction::StartRegion { cfg, audio_pid } => {
                    ShowWindow(hw, SW_HIDE);
                    stop_probe_and_wait();
                    super::region::start(cfg, audio_pid);
                    DestroyWindow(hw);
                    return 0;
                }
                StudioAction::StartRecording { cfg, target_hwnd, audio_pid, rect, hmon, hz } => {
                    ShowWindow(hw, SW_HIDE);
                    let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                    stop_probe_and_wait();
                    super::start_configured(cfg, target_hwnd, audio_pid, rect, hmon, hz);
                    DestroyWindow(hw);
                    return 0;
                }
            }
            if IsWindow(hw) != 0 {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONUP => {
            let was_drag = try_with_st_mut(|s| {
                let d = s.drag != 0;
                s.drag = 0;
                d
            })
            .unwrap_or(false);
            if was_drag {
                ReleaseCapture();
            }
        }
        WM_CAPTURECHANGED => {
            try_with_st_mut(|s| s.drag = 0);
        }
        WM_KEYDOWN if wp as u16 == VK_ESCAPE => {
            DestroyWindow(hw);
        }
        WM_DESTROY => {
            try_with_st_mut(|s| s.res = None);
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hw, msg, wp, lp),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> StudioState {
        let cfg = RecorderConfig::default();
        let live = Arc::new(LiveAudioControls::from_cfg(&cfg));
        StudioState {
            dpi: 96,
            cfg,
            monitors: vec![
                MonitorInfo { hmon: 1, label: "Monitor 1".into(), rect: (0, 0, 1920, 1080), hz: 180 },
                MonitorInfo { hmon: 2, label: "Monitor 2".into(), rect: (1920, 0, 3840, 1080), hz: 60 },
            ],
            windows: vec![
                AppTarget { hwnd: 101, pid: 1001, title: "App One".into(), exe: "app1".into(), is_iconic: false },
                AppTarget { hwnd: 102, pid: 1002, title: "App Two".into(), exe: "app2".into(), is_iconic: false },
            ],
            mics: vec![
                AudioDev { id: "mic-1".into(), name: "Mic One".into(), default: true },
                AudioDev { id: "mic-2".into(), name: "Mic Two".into(), default: false },
            ],
            selected_win: 0,
            selected_audio_app: 0,
            live,
            probe_stop: Arc::new(AtomicBool::new(false)),
            probe_done: Arc::new(AtomicBool::new(true)),
            hits: Vec::new(),
            hover: None,
            drag: 0,
            last_vu: (0, 0, false),
            res: None,
        }
    }

    #[test]
    fn modal_action_runs_without_holding_refcell_borrow() {
        ST.set(Some(test_state()));
        let rc = RECT { left: 10, top: 20, right: 200, bottom: 44 };
        let action = unsafe { prepare_click_action(rc, Hit::Minimize) };
        assert!(matches!(action, StudioAction::Minimize));

        let act = unsafe { prepare_click_action(rc, Hit::WinPick) };
        assert!(matches!(act, StudioAction::PickWindow { current: 0, .. }));
        // Critical invariant: ST must NOT be borrowed while TrackPopupMenu / IFileOpenDialog runs.
        ST.with(|cell| {
            assert!(cell.try_borrow().is_ok());
            assert!(cell.try_borrow_mut().is_ok());
        });
        apply_picker_result(PickerResult::Window(1), false);
        assert_eq!(try_with_st(|s| s.selected_win), Some(1));

        let act_dir = unsafe { prepare_click_action(rc, Hit::DirPick) };
        assert!(matches!(act_dir, StudioAction::PickDir { .. }));
        ST.with(|cell| assert!(cell.try_borrow_mut().is_ok()));

        // Even under a forced outer borrow, defensive WndProc paths must never panic.
        ST.with(|cell| {
            let _guard = cell.try_borrow_mut().unwrap();
            assert!(unsafe { hit_test(15, 25) }.is_none());
            unsafe {
                studio_proc(null_mut(), WM_TIMER, VU_TIMER, 0);
                studio_proc(null_mut(), WM_CAPTURECHANGED, 0, 0);
            }
        });
        ST.set(None);
    }

    #[test]
    fn vu_dirty_check_skips_redundant_repaints() {
        let mut last = (0u32, 0u32, false);
        assert!(!vu_changed(&mut last, (0, 0, false)));
        assert!(vu_changed(&mut last, (120, 0, false)));
        assert_eq!(last, (120, 0, false));
        assert!(!vu_changed(&mut last, (120, 0, false)));
        assert!(vu_changed(&mut last, (120, 0, true)));
        assert_eq!(last, (120, 0, true));
    }

    #[test]
    fn capture_changed_clears_active_slider_drag() {
        let mut st = test_state();
        st.drag = 1;
        ST.set(Some(st));
        assert_eq!(unsafe { studio_proc(null_mut(), WM_NCCALCSIZE, 1, 0) }, 0);
        unsafe { studio_proc(null_mut(), WM_CAPTURECHANGED, 0, 0) };
        assert_eq!(ST.with_borrow(|s| s.as_ref().unwrap().drag), 0);
        ST.set(None);
    }

    /// Reproduces the exact v0.9.0 0xc0000409 crash on a real isolated Win32 desktop:
    /// opens `RustdowsRecStudio`, clicks `WinPick` to enter `TrackPopupMenu`'s modal loop,
    /// and blasts re-entrant `WM_PAINT`, `WM_TIMER` (`VU_TIMER`), `WM_NCHITTEST`, and `WM_MOUSEMOVE`
    /// while the popup menu is live — proving zero RefCell re-entrancy panic.
    #[test]
    fn live_track_popup_menu_reentrancy_never_panics() {
        use windows_sys::Win32::{
            System::{
                StationsAndDesktops::*,
                Threading::GetCurrentThreadId,
            },
            UI::Input::Ime::ImmDisableIME,
        };
        let handle = thread::spawn(|| unsafe {
            let original = GetThreadDesktop(GetCurrentThreadId());
            let dname = crate::wide(&format!("RustdowsStudioReentTest-{}", std::process::id()));
            let desk = CreateDesktopW(dname.as_ptr(), null(), null(), 0, DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS, null());
            assert!(!desk.is_null());
            assert_ne!(SetThreadDesktop(desk), 0);
            ImmDisableIME(GetCurrentThreadId());

            let mut st = test_state();
            st.cfg.mode = CaptureMode::Window;
            ST.set(Some(st));
            let hi = GetModuleHandleW(null());
            let cls = crate::wide("RustdowsRecStudioReentTest");
            let mut wc: WNDCLASSW = zeroed();
            wc.hInstance = hi;
            wc.lpfnWndProc = Some(studio_proc);
            wc.lpszClassName = cls.as_ptr();
            RegisterClassW(&wc);
            let hw = CreateWindowExW(WS_EX_TOOLWINDOW, cls.as_ptr(), null(), WS_POPUP | WS_VISIBLE, 0, 0, W_LOGICAL, H_LOGICAL, null_mut(), null_mut(), hi, null());
            assert!(!hw.is_null());
            // Paint once to populate `hits`.
            InvalidateRect(hw, null(), 0);
            UpdateWindow(hw);

            let win_rc = try_with_st(|s| s.hits.iter().copied().find(|(_, h)| *h == Hit::WinPick).map(|(r, _)| r)).flatten().expect("WinPick hitbox");
            let cx = (win_rc.left + win_rc.right) / 2;
            let cy = (win_rc.top + win_rc.bottom) / 2;
            let lparam = ((cy as u32 & 0xFFFF) << 16 | (cx as u32 & 0xFFFF)) as LPARAM;

            // Helper thread fires re-entrant messages while TrackPopupMenu is open, then cancels the menu.
            let hw_raw = hw as isize;
            let blaster = thread::spawn(move || {
                thread::sleep(Duration::from_millis(80));
                let h = hw_raw as HWND;
                for _ in 0..5 {
                    PostMessageW(h, WM_TIMER, VU_TIMER, 0);
                    PostMessageW(h, WM_MOUSEMOVE, 0, lparam);
                    InvalidateRect(h, null(), 0);
                    let mut out = 0usize;
                    SendMessageTimeoutW(h, WM_NCHITTEST, 0, lparam, SMTO_ABORTIFHUNG, 500, &mut out);
                    thread::sleep(Duration::from_millis(25));
                }
                PostMessageW(h, WM_CANCELMODE, 0, 0);
            });

            // Synchronous WM_LBUTTONDOWN enters TrackPopupMenu modal loop!
            SendMessageW(hw, WM_LBUTTONDOWN, 0, lparam);
            blaster.join().expect("blaster thread");

            assert_ne!(IsWindow(hw), 0);
            assert!(!MODAL_OPEN.get(), "MODAL_OPEN must reset after TrackPopupMenu exits");
            DestroyWindow(hw);
            ST.set(None);
            UnregisterClassW(cls.as_ptr(), hi);
            SetThreadDesktop(original);
            CloseDesktop(desk);
        });
        handle.join().expect("isolated desktop modal re-entrancy test panicked!");
    }
}
