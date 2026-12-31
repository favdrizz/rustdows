//! Floating recording control capsule, countdown overlay, and hook-free click-highlight ring.
//! Zero global mouse hooks — polls `GetAsyncKeyState` safely on a 20 ms timer while recording.

use super::{
    audio::LiveAudioControls,
    plan::{self, Rt},
};
use std::{
    cell::Cell,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed},
    },
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Dwm::DwmSetWindowAttribute,
        Gdi::*,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Input::KeyboardAndMouse::{GetAsyncKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_LBUTTON, VK_RBUTTON},
        WindowsAndMessaging::*,
    },
};
use rustdows_common::style::{icon_face, pal, rgb, style, ui_face};

pub(super) const OVER_MSG: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const RING_TIMER: usize = 2;
const CLICK_HIDE_TIMER: usize = 3;

#[derive(Clone, Copy)]
pub(super) struct HudState {
    pub dpi: i32,
    pub pause_rc: RECT,
    pub mic_rc: RECT,
    pub stop_rc: RECT,
    pub show_mic: bool,
    pub hot: u8, // 0 none, 1 pause, 2 mic, 3 stop
}

pub(super) struct HudShared {
    pub stop: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub time_100ns: Arc<AtomicI64>,
    pub fps: Arc<AtomicU32>,
    pub unlimited: bool,
    pub live: Arc<LiveAudioControls>,
    pub click_ring: bool,
    pub click_hwnd: HWND,
    pub click_down: (bool, bool),
    pub low_bat_pct: Option<u8>,
    pub bat_ticks: u8,
}

thread_local! {
    static HUD_UI: Cell<HudState> = const {
        Cell::new(HudState {
            dpi: 96,
            pause_rc: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            mic_rc: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            stop_rc: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            show_mic: false,
            hot: 0,
        })
    };
    static HUD_SHARED: std::cell::RefCell<Option<HudShared>> = const { std::cell::RefCell::new(None) };
    static CD_NUM: Cell<u32> = const { Cell::new(0) };
    static CD_DPI: Cell<i32> = const { Cell::new(96) };
    static CLICK_COLOR: Cell<u32> = const { Cell::new(0) };
}

fn try_with_hud<R>(f: impl FnOnce(&HudShared) -> R) -> Option<R> {
    HUD_SHARED.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(f)))
}

fn try_with_hud_mut<R>(f: impl FnOnce(&mut HudShared) -> R) -> Option<R> {
    HUD_SHARED.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

unsafe fn ui_font(dpi: i32, px: i32, weight: i32) -> HFONT {
    CreateFontW(-px * dpi / 96, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, crate::wide(ui_face()).as_ptr())
}

unsafe fn ico_font(dpi: i32, px: i32) -> HFONT {
    CreateFontW(-px * dpi / 96, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, crate::wide(icon_face()).as_ptr())
}

/// Optional centered countdown (`3`, `2`, `1`) before capture starts. Excluded from capture.
pub(super) unsafe fn run_countdown(r: Rt, secs: u32, hide_from_capture: bool, cancel: &AtomicBool) {
    if secs == 0 {
        return;
    }
    let mon = MonitorFromRect(&RECT { left: r.0, top: r.1, right: r.2, bottom: r.3 }, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(mon, &mut mi);
    let (mut dpi, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
    let dpi = dpi.max(96) as i32;
    CD_DPI.set(dpi);
    let sz = 140 * dpi / 96;
    let cx = (mi.rcMonitor.left + mi.rcMonitor.right - sz) / 2;
    let cy = (mi.rcMonitor.top + mi.rcMonitor.bottom - sz) / 2;
    let hi = GetModuleHandleW(null());
    let cls = crate::wide("RustdowsRecCountdown");
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(countdown_proc);
    wc.lpszClassName = cls.as_ptr();
    RegisterClassW(&wc);
    let hw = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        cls.as_ptr(),
        null(),
        WS_POPUP,
        cx,
        cy,
        sz,
        sz,
        null_mut(),
        null_mut(),
        hi,
        null(),
    );
    if hw.is_null() {
        return;
    }
    let rgn = CreateRoundRectRgn(0, 0, sz + 1, sz + 1, sz, sz);
    SetWindowRgn(hw, rgn, 1);
    SetLayeredWindowAttributes(hw, 0, 225, LWA_ALPHA);
    if hide_from_capture {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE);
    }
    ShowWindow(hw, SW_SHOWNOACTIVATE);
    for left in (1..=secs).rev() {
        if cancel.load(Relaxed) {
            break;
        }
        CD_NUM.set(left);
        InvalidateRect(hw, null(), 0);
        UpdateWindow(hw);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < until && !cancel.load(Relaxed) {
            let mut m: MSG = zeroed();
            while PeekMessageW(&mut m, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    DestroyWindow(hw);
}

unsafe extern "system" fn countdown_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps: PAINTSTRUCT = zeroed();
        let dc = BeginPaint(hw, &mut ps);
        let mut c: RECT = zeroed();
        GetClientRect(hw, &mut c);
        let br = CreateSolidBrush(rgb(20, 20, 24));
        FillRect(dc, &c, br);
        DeleteObject(br);
        let f = ui_font(CD_DPI.get(), 58, 700);
        let old = SelectObject(dc, f);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(255, 255, 255));
        let txt = crate::wide(&CD_NUM.get().to_string());
        DrawTextW(dc, txt.as_ptr(), -1, &mut c, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        SelectObject(dc, old);
        DeleteObject(f);
        EndPaint(hw, &ps);
        return 0;
    }
    DefWindowProcW(hw, msg, wp, lp)
}

unsafe extern "system" fn click_ring_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps: PAINTSTRUCT = zeroed();
        let dc = BeginPaint(hw, &mut ps);
        let mut c: RECT = zeroed();
        GetClientRect(hw, &mut c);
        let bg = CreateSolidBrush(rgb(0, 0, 0));
        FillRect(dc, &c, bg);
        DeleteObject(bg);
        let col = CLICK_COLOR.get();
        let pen = CreatePen(PS_SOLID, 3, col);
        let op = SelectObject(dc, pen);
        let ob = SelectObject(dc, GetStockObject(NULL_BRUSH));
        Ellipse(dc, 3, 3, c.right - 3, c.bottom - 3);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        DeleteObject(pen);
        EndPaint(hw, &ps);
        return 0;
    }
    DefWindowProcW(hw, msg, wp, lp)
}

/// Creates the optional region border frame and the floating control capsule.
pub(super) unsafe fn create_hud(
    r: Rt,
    show_frame: bool,
    hide_hud: bool,
    show_mic: bool,
    click_ring: bool,
    unlimited: bool,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    time_100ns: Arc<AtomicI64>,
    fps: Arc<AtomicU32>,
    live: Arc<LiveAudioControls>,
) -> (HWND, HWND) {
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    let mon = MonitorFromRect(&RECT { left: r.0, top: r.1, right: r.2, bottom: r.3 }, MONITOR_DEFAULTTONEAREST);
    GetMonitorInfoW(mon, &mut mi);
    let (m, work) = (mi.rcMonitor, mi.rcWork);
    let (mut dpi, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
    let dpi = dpi.max(96) as i32;
    let px = |v: i32| v * dpi / 96;

    let hi = GetModuleHandleW(null());
    let (ring_cls, pill_cls, clk_cls) = (crate::wide("RustdowsRecFrame"), crate::wide("RustdowsRec"), crate::wide("RustdowsRecClick"));
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(DefWindowProcW);
    wc.hbrBackground = CreateSolidBrush(rgb(255, 69, 58));
    wc.lpszClassName = ring_cls.as_ptr();
    if RegisterClassW(&wc) == 0 {
        DeleteObject(wc.hbrBackground);
    }
    wc.lpfnWndProc = Some(click_ring_proc);
    wc.hbrBackground = null_mut();
    wc.lpszClassName = clk_cls.as_ptr();
    RegisterClassW(&wc);

    wc.lpfnWndProc = Some(pill_proc);
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = pill_cls.as_ptr();
    RegisterClassW(&wc);

    let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let mut ring = null_mut();
    if show_frame && r != (m.left, m.top, m.right, m.bottom) {
        let b = px(2).max(2);
        let (w, h) = (r.2 - r.0 + 2 * b, r.3 - r.1 + 2 * b);
        ring = CreateWindowExW(ex | WS_EX_LAYERED | WS_EX_TRANSPARENT, ring_cls.as_ptr(), null(), WS_POPUP, r.0 - b, r.1 - b, w, h, null_mut(), null_mut(), hi, null());
        if !ring.is_null() {
            let (all, hole) = (CreateRectRgn(0, 0, w, h), CreateRectRgn(b, b, w - b, h - b));
            CombineRgn(all, all, hole, RGN_DIFF);
            DeleteObject(hole);
            SetWindowRgn(ring, all, 0);
            SetLayeredWindowAttributes(ring, 0, 255, LWA_ALPHA);
            SetWindowDisplayAffinity(ring, WDA_EXCLUDEFROMCAPTURE);
            ShowWindow(ring, SW_SHOWNOACTIVATE);
        }
    }

    let click_hwnd = if click_ring {
        let s = px(44);
        let cw = CreateWindowExW(
            ex | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            clk_cls.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            s,
            s,
            null_mut(),
            null_mut(),
            hi,
            null(),
        );
        if !cw.is_null() {
            SetLayeredWindowAttributes(cw, rgb(0, 0, 0), 210, LWA_COLORKEY | LWA_ALPHA);
        }
        cw
    } else {
        null_mut()
    };

    // Capsule layout: [ ● 0:00  MAX / 120 FPS | ⏸ | (🎤) | ⏹ Durdur ]
    let h = px(42);
    let pad = px(6);
    let btn = px(30);
    let stop_w = px(82);
    let mic_w = if show_mic { btn + px(4) } else { 0 };
    let w = px(14 + 10 + 8 + 56 + 6 + 64 + 8) + btn + px(4) + mic_w + stop_w + pad;
    let stop_rc = RECT { left: w - pad - stop_w, top: (h - btn) / 2, right: w - pad, bottom: (h + btn) / 2 };
    let mic_rc = if show_mic {
        RECT { left: stop_rc.left - px(6) - btn, top: (h - btn) / 2, right: stop_rc.left - px(6), bottom: (h + btn) / 2 }
    } else {
        RECT::default()
    };
    let pause_right = if show_mic { mic_rc.left - px(4) } else { stop_rc.left - px(6) };
    let pause_rc = RECT { left: pause_right - btn, top: (h - btn) / 2, right: pause_right, bottom: (h + btn) / 2 };

    let init_bat = rustdows_common::power::battery_status();
    let init_low = init_bat.is_low().then_some(init_bat.percent).flatten();
    HUD_UI.set(HudState { dpi, pause_rc, mic_rc, stop_rc, show_mic, hot: 0 });
    HUD_SHARED.set(Some(HudShared {
        stop,
        paused,
        time_100ns,
        fps,
        unlimited,
        live,
        click_ring,
        click_hwnd,
        click_down: (false, false),
        low_bat_pct: init_low,
        bat_ticks: 0,
    }));

    let (x, y) = plan::pill_at(r, (work.left, work.top, work.right, work.bottom), w, h, px(12));
    let pill = CreateWindowExW(ex, pill_cls.as_ptr(), null(), WS_POPUP, x, y, w, h, null_mut(), null_mut(), hi, null());
    if !pill.is_null() {
        let round: i32 = if style().square() { 1 } else { 2 };
        DwmSetWindowAttribute(pill, 33, &round as *const _ as *const _, 4);
        if hide_hud {
            SetWindowDisplayAffinity(pill, WDA_EXCLUDEFROMCAPTURE);
        }
        ShowWindow(pill, SW_SHOWNOACTIVATE);
        SetTimer(pill, 1, 200, None);
        if click_ring && !click_hwnd.is_null() {
            SetTimer(pill, RING_TIMER, 20, None);
        }
    }
    (ring, pill)
}

unsafe fn paint_hud(hw: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(hw, &mut ps);
    let mut c: RECT = zeroed();
    GetClientRect(hw, &mut c);
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, c.right, c.bottom));
    let old = SelectObject(dc, bmp);
    let ui = HUD_UI.get();
    let px = |v: i32| v * ui.dpi / 96;
    let p = pal();
    let bg_col = if style().light() { rgb(246, 246, 248) } else { rgb(24, 24, 28) };
    let bg = CreateSolidBrush(bg_col);
    FillRect(dc, &c, bg);
    DeleteObject(bg);
    SetBkMode(dc, TRANSPARENT as i32);

    let (time, paused, saving, fps, unlimited, app_muted, app_vu, mic_muted, mic_vu, low_bat) = try_with_hud(|sh| {
        (
            sh.time_100ns.load(Relaxed),
            sh.paused.load(Relaxed),
            sh.stop.load(Relaxed),
            sh.fps.load(Relaxed),
            sh.unlimited,
            sh.live.app_muted.load(Relaxed),
            sh.live.app_peak_vu.load(Relaxed),
            sh.live.mic_muted.load(Relaxed),
            sh.live.mic_peak_vu.load(Relaxed),
            sh.low_bat_pct,
        )
    })
    .unwrap_or((0, false, false, 60, false, false, 0, false, 0, None));
    let f = ui_font(ui.dpi, 13, 600);
    let fs = ui_font(ui.dpi, 11, 500);
    let fi = ico_font(ui.dpi, 13);
    let of = SelectObject(dc, f);
    let one = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;

    // Subtle Liquid Glass capsule border
    crate::widgets::fill_round_bordered(
        dc,
        0.5,
        0.5,
        c.right as f32 - 1.0,
        c.bottom as f32 - 1.0,
        px(8) as f32,
        bg_col,
        0.96,
        rgb(96, 102, 124),
        0.48,
        1.0,
    );

    if saving {
        SetTextColor(dc, p.text);
        let s = crate::wide(t!("Сохранение…", "Saving…", tr: "Kaydediliyor…", zh: "正在保存…", tw: "正在儲存…", uk: "Збереження…"));
        let mut tr = c;
        DrawTextW(dc, s.as_ptr(), -1, &mut tr, one | DT_CENTER);
    } else {
        // Recording dot (amber when paused, red when active).
        let dot_col = if paused { rgb(255, 159, 10) } else { rgb(255, 69, 58) };
        let d = px(10) as f32;
        crate::fill_round(dc, px(14) as f32, (c.bottom as f32 - d) * 0.5, d, d, d * 0.5, dot_col, 1.0);
        // Timer
        SetTextColor(dc, p.text);
        let mut tr = RECT { left: px(32), top: 0, right: px(84), bottom: c.bottom };
        let ttxt = crate::wide(&plan::time_text((time.max(0) / 10_000_000) as u64));
        DrawTextW(dc, ttxt.as_ptr(), -1, &mut tr, one);
        // FPS badge (`MAX` / live measured FPS in Unlimited VFR mode, or low-battery alert on laptops <= 20%)
        SelectObject(dc, fs);
        let mut fr = RECT { left: px(82), top: 0, right: ui.pause_rc.left - px(4), bottom: c.bottom };
        let fps_label = if let Some(bp) = low_bat {
            SetTextColor(dc, if bp <= 10 { rgb(255, 69, 58) } else { rgb(255, 179, 64) });
            format!("🪫 {bp}%")
        } else if unlimited {
            SetTextColor(dc, rgb(120, 200, 255));
            if fps > 0 {
                format!("{fps} MAX")
            } else {
                t!("Без лим.", "MAX FPS", tr: "SINIRSIZ", tw: "無限制").into()
            }
        } else {
            SetTextColor(dc, p.dim);
            format!("{fps} FPS")
        };
        let ftxt = crate::wide(&fps_label);
        DrawTextW(dc, ftxt.as_ptr(), -1, &mut fr, one);

        // Live game / app audio mini-meter bar along the left status zone
        let meter_w = (ui.pause_rc.left - px(20)).max(px(40)) as f32;
        let meter_y = (c.bottom - px(5)) as f32;
        let meter_h = px(2).max(2) as f32;
        crate::fill_round(dc, px(14) as f32, meter_y, meter_w, meter_h, 1.0, rgb(48, 52, 64), 0.75);
        if !app_muted && app_vu > 15 {
            let frac = (app_vu as f32 / 1000.0).clamp(0.06, 1.0);
            let aw = (meter_w * frac).max(3.0);
            let acol = if app_vu > 850 { rgb(255, 69, 58) } else { rgb(64, 196, 255) };
            crate::fill_round(dc, px(14) as f32, meter_y, aw, meter_h, 1.0, acol, 1.0);
        }

        // Pause button
        let draw_btn = |rc: RECT, active_col: u32| {
            crate::fill_round(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, px(8) as f32, active_col, 1.0);
        };
        draw_btn(ui.pause_rc, if ui.hot == 1 { p.active } else { rgb(46, 46, 54) });
        SelectObject(dc, fi);
        SetTextColor(dc, if paused { rgb(255, 159, 10) } else { rgb(245, 245, 248) });
        let mut pr = ui.pause_rc;
        let pg = crate::wide(if paused { "\u{E768}" } else { "\u{E769}" });
        DrawTextW(dc, pg.as_ptr(), -1, &mut pr, one | DT_CENTER);

        // Optional Mic button + live mini activity bar
        if ui.show_mic {
            draw_btn(ui.mic_rc, if mic_muted { rgb(120, 38, 36) } else if ui.hot == 2 { p.active } else { rgb(46, 46, 54) });
            SetTextColor(dc, if mic_muted { rgb(255, 120, 115) } else { rgb(48, 209, 88) });
            let mut mr = ui.mic_rc;
            let mg = crate::wide(if mic_muted { "\u{F781}" } else { "\u{E720}" });
            DrawTextW(dc, mg.as_ptr(), -1, &mut mr, one | DT_CENTER);
            if !mic_muted && mic_vu > 15 {
                let frac = (mic_vu as f32 / 1000.0).clamp(0.1, 1.0);
                let bw = ((ui.mic_rc.right - ui.mic_rc.left - px(8)) as f32 * frac).max(3.0);
                let bcol = if mic_vu > 850 { rgb(255, 69, 58) } else { rgb(48, 209, 88) };
                crate::fill_round(dc, (ui.mic_rc.left + px(4)) as f32, (ui.mic_rc.bottom - px(4)) as f32, bw, px(2).max(2) as f32, 1.0, bcol, 1.0);
            }
        }

        // Stop button
        draw_btn(ui.stop_rc, if ui.hot == 3 { rgb(220, 50, 42) } else { rgb(185, 42, 36) });
        let q = px(9);
        let qt = (c.bottom - q) / 2;
        let sq = CreateSolidBrush(rgb(255, 255, 255));
        FillRect(dc, &RECT { left: ui.stop_rc.left + px(11), top: qt, right: ui.stop_rc.left + px(11) + q, bottom: qt + q }, sq);
        DeleteObject(sq);
        SelectObject(dc, f);
        SetTextColor(dc, rgb(255, 255, 255));
        let mut sr = RECT { left: ui.stop_rc.left + px(26), top: ui.stop_rc.top, right: ui.stop_rc.right - px(6), bottom: ui.stop_rc.bottom };
        let stxt = crate::wide(crate::stop_text());
        DrawTextW(dc, stxt.as_ptr(), -1, &mut sr, one);
    }

    SelectObject(dc, of);
    DeleteObject(f);
    DeleteObject(fs);
    DeleteObject(fi);
    BitBlt(wdc, 0, 0, c.right, c.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    EndPaint(hw, &ps);
}

fn hit_btn(ui: HudState, x: i32, y: i32) -> u8 {
    let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    if inside(ui.pause_rc) {
        1
    } else if ui.show_mic && inside(ui.mic_rc) {
        2
    } else if inside(ui.stop_rc) {
        3
    } else {
        0
    }
}

unsafe fn hud_client_pt(hw: HWND, lp: LPARAM) -> (i32, i32) {
    let mut w: RECT = zeroed();
    GetWindowRect(hw, &mut w);
    ((lp & 0xffff) as i16 as i32 - w.left, (lp >> 16 & 0xffff) as i16 as i32 - w.top)
}

unsafe extern "system" fn pill_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => paint_hud(hw),
        WM_TIMER if wp == 1 => {
            try_with_hud_mut(|sh| {
                sh.bat_ticks = sh.bat_ticks.wrapping_add(1);
                if sh.bat_ticks >= 10 {
                    sh.bat_ticks = 0;
                    let bat = rustdows_common::power::battery_status();
                    sh.low_bat_pct = bat.is_low().then_some(bat.percent).flatten();
                }
            });
            InvalidateRect(hw, null(), 0);
        }
        WM_TIMER if wp == RING_TIMER => {
            let show = try_with_hud_mut(|sh| {
                if !sh.click_ring || sh.click_hwnd.is_null() {
                    return None;
                }
                let l = (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0;
                let r = (GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0;
                let edge_l = l && !sh.click_down.0;
                let edge_r = r && !sh.click_down.1;
                sh.click_down = (l, r);
                if edge_l || edge_r {
                    Some((sh.click_hwnd, if edge_r { rgb(255, 159, 10) } else { rgb(10, 132, 255) }))
                } else {
                    None
                }
            })
            .flatten();
            if let Some((cw, col)) = show {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let sz = 44 * HUD_UI.get().dpi / 96;
                CLICK_COLOR.set(col);
                SetWindowPos(cw, HWND_TOPMOST, pt.x - sz / 2, pt.y - sz / 2, sz, sz, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                InvalidateRect(cw, null(), 0);
                SetTimer(hw, CLICK_HIDE_TIMER, 160, None);
            }
        }
        WM_TIMER if wp == CLICK_HIDE_TIMER => {
            KillTimer(hw, CLICK_HIDE_TIMER);
            if let Some(cw) = try_with_hud(|sh| sh.click_hwnd).filter(|cw| !cw.is_null()) {
                ShowWindow(cw, SW_HIDE);
            }
        }
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => {
            let (x, y) = hud_client_pt(hw, lp);
            return if hit_btn(HUD_UI.get(), x, y) != 0 { HTCLIENT as LRESULT } else { HTCAPTION as LRESULT };
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            let mut ui = HUD_UI.get();
            let h = hit_btn(ui, x, y);
            if ui.hot != h {
                ui.hot = h;
                HUD_UI.set(ui);
                InvalidateRect(hw, null(), 0);
            }
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hw, dwHoverTime: 0 };
            TrackMouseEvent(&mut t);
        }
        WM_MOUSELEAVE => {
            let mut ui = HUD_UI.get();
            if ui.hot != 0 {
                ui.hot = 0;
                HUD_UI.set(ui);
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            match hit_btn(HUD_UI.get(), x, y) {
                1 => {
                    try_with_hud(|sh| {
                        let prev = sh.paused.load(Relaxed);
                        sh.paused.store(!prev, Relaxed);
                    });
                }
                2 => {
                    try_with_hud(|sh| {
                        let prev = sh.live.mic_muted.load(Relaxed);
                        sh.live.mic_muted.store(!prev, Relaxed);
                    });
                }
                3 => {
                    try_with_hud(|sh| sh.stop.store(true, Relaxed));
                }
                _ => {}
            }
            InvalidateRect(hw, null(), 0);
        }
        OVER_MSG => {
            DestroyWindow(hw);
        }
        WM_ENDSESSION if wp != 0 => {
            try_with_hud(|sh| sh.stop.store(true, Relaxed));
            let mut m: MSG = zeroed();
            for _ in 0..80 {
                if PeekMessageW(&mut m, hw, OVER_MSG, OVER_MSG, PM_REMOVE) != 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            DestroyWindow(hw);
        }
        WM_DESTROY => {
            let click_hw = HUD_SHARED.with(|c| {
                c.try_borrow_mut()
                    .ok()
                    .and_then(|mut s| s.take())
                    .map_or(null_mut(), |sh| sh.click_hwnd)
            });
            if !click_hw.is_null() {
                DestroyWindow(click_hw);
            }
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hw, msg, wp, lp),
    }
    0
}
