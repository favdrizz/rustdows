//! Standalone virtual-screen region selector overlay (`RustdowsStudioRegion`).
//! Drag to select a capture area; release to record; Esc or right-click cancels.

use super::{
    cfg::{AppAudioMode, CaptureMode, RecorderConfig},
    plan::{self, Rt},
};
use rustdows_common::style::{rgb, ui_face};
use std::{
    cell::RefCell,
    mem::zeroed,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmFlush, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::SetThreadDpiAwarenessContext,
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE},
        WindowsAndMessaging::*,
    },
};

static REGION_ACTIVE: AtomicBool = AtomicBool::new(false);

struct RegionState {
    orig: HBITMAP,
    dim: HBITMAP,
    vx: i32,
    vy: i32,
    w: i32,
    h: i32,
    dragging: bool,
    start: (i32, i32),
    cur: (i32, i32),
    chosen: Option<Rt>,
    font: HFONT,
    cfg: RecorderConfig,
    audio_pid: u32,
}

thread_local! {
    static RS: RefCell<Option<RegionState>> = const { RefCell::new(None) };
}

pub(crate) fn is_active() -> bool {
    REGION_ACTIVE.load(Relaxed)
}

/// Arms region selection synchronously so the host process never exits before the overlay opens.
pub(crate) fn start(cfg: RecorderConfig, audio_pid: u32) {
    if REGION_ACTIVE.swap(true, Relaxed) {
        return;
    }
    thread::spawn(move || {
        unsafe { run(cfg, audio_pid) };
        REGION_ACTIVE.store(false, Relaxed);
        super::ipc::notify_host_idle();
    });
}

fn norm_rect(a: (i32, i32), b: (i32, i32)) -> Rt {
    (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
}

unsafe fn run(cfg: RecorderConfig, audio_pid: u32) {
    SetThreadDpiAwarenessContext(-4isize as _);
    let (vx, vy, w, h) = (
        GetSystemMetrics(SM_XVIRTUALSCREEN),
        GetSystemMetrics(SM_YVIRTUALSCREEN),
        GetSystemMetrics(SM_CXVIRTUALSCREEN),
        GetSystemMetrics(SM_CYVIRTUALSCREEN),
    );
    if w <= 0 || h <= 0 {
        return;
    }
    let scr = GetDC(null_mut());
    let (m_orig, m_dim, m_one) = (CreateCompatibleDC(scr), CreateCompatibleDC(scr), CreateCompatibleDC(scr));
    let (orig, dim, black) = (
        CreateCompatibleBitmap(scr, w, h),
        CreateCompatibleBitmap(scr, w, h),
        CreateCompatibleBitmap(scr, 1, 1),
    );
    let (o1, o2, o3) = (SelectObject(m_orig, orig), SelectObject(m_dim, dim), SelectObject(m_one, black));
    BitBlt(m_orig, 0, 0, w, h, scr, vx, vy, SRCCOPY | 0x4000_0000);
    BitBlt(m_dim, 0, 0, w, h, m_orig, 0, 0, SRCCOPY);
    PatBlt(m_one, 0, 0, 1, 1, BLACKNESS);
    AlphaBlend(
        m_dim,
        0,
        0,
        w,
        h,
        m_one,
        0,
        0,
        1,
        1,
        BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 125, AlphaFormat: 0 },
    );
    SelectObject(m_orig, o1);
    SelectObject(m_dim, o2);
    SelectObject(m_one, o3);
    for d in [m_orig, m_dim, m_one] {
        DeleteDC(d);
    }
    DeleteObject(black);
    ReleaseDC(null_mut(), scr);

    let font = CreateFontW(-14, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, crate::wide(ui_face()).as_ptr());
    RS.set(Some(RegionState {
        orig,
        dim,
        vx,
        vy,
        w,
        h,
        dragging: false,
        start: (0, 0),
        cur: (0, 0),
        chosen: None,
        font,
        cfg,
        audio_pid,
    }));

    let hi = GetModuleHandleW(null());
    let cls = crate::wide("RustdowsStudioRegion");
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(region_proc);
    wc.hCursor = LoadCursorW(null_mut(), IDC_CROSS);
    wc.lpszClassName = cls.as_ptr();
    RegisterClassW(&wc);

    let hw = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        cls.as_ptr(),
        crate::wide("Rustdows Studio Region").as_ptr(),
        WS_POPUP | WS_VISIBLE,
        vx,
        vy,
        w,
        h,
        null_mut(),
        null_mut(),
        hi,
        null(),
    );
    if !hw.is_null() {
        crate::force_fg(hw);
        let mut msg: MSG = zeroed();
        while rustdows_common::msg::next(&mut msg) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if let Some(st) = RS.take() {
        DeleteObject(st.font);
        DeleteObject(st.orig);
        DeleteObject(st.dim);
        if let Some(r) = st.chosen {
            let _ = DwmFlush();
            let mut c = st.cfg;
            c.mode = CaptureMode::Region;
            if c.app_audio == AppAudioMode::Muted && !c.mic_enabled {
                // Keep explicit muted preference.
            }
            let hz = cfg_hz_for_rect(r, c.monitor_idx);
            super::start_configured(c, None, st.audio_pid, r, 0, hz);
        }
    }
}

unsafe fn cfg_hz_for_rect(r: Rt, fallback_idx: usize) -> u32 {
    let mons = super::cfg::list_monitors();
    let cx = (r.0 + r.2) / 2;
    let cy = (r.1 + r.3) / 2;
    mons.iter()
        .find(|m| cx >= m.rect.0 && cx < m.rect.2 && cy >= m.rect.1 && cy < m.rect.3)
        .or_else(|| mons.get(fallback_idx))
        .or_else(|| mons.first())
        .map_or(60, |m| m.hz)
}

unsafe fn paint(hw: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(hw, &mut ps);
    RS.with(|cell| {
        let Ok(g) = cell.try_borrow() else { return };
        let Some(s) = g.as_ref() else { return };
        let mem = CreateCompatibleDC(wdc);
        let buf = CreateCompatibleBitmap(wdc, s.w, s.h);
        let ob = SelectObject(mem, buf);

        let src = CreateCompatibleDC(wdc);
        let os = SelectObject(src, s.dim);
        BitBlt(mem, 0, 0, s.w, s.h, src, 0, 0, SRCCOPY);

        if s.dragging {
            let (l, t, r, b) = norm_rect(s.start, s.cur);
            if r > l && b > t {
                SelectObject(src, s.orig);
                BitBlt(mem, l, t, r - l, b - t, src, l, t, SRCCOPY);
                let pen = CreatePen(PS_SOLID, 2, rgb(255, 69, 58));
                let op = SelectObject(mem, pen);
                let obr = SelectObject(mem, GetStockObject(NULL_BRUSH));
                Rectangle(mem, l, t, r, b);
                SelectObject(mem, obr);
                SelectObject(mem, op);
                DeleteObject(pen);

                let lbl = format!("{} × {}", r - l, b - t);
                let px = l;
                let py = if t >= 34 { t - 32 } else { b + 6 };
                crate::fill_round(mem, px as f32, py as f32, 108.0, 26.0, 6.0, rgb(24, 24, 30), 0.92);
                SelectObject(mem, s.font);
                SetBkMode(mem, TRANSPARENT as i32);
                SetTextColor(mem, rgb(248, 248, 252));
                let mut tr = RECT { left: px, top: py, right: px + 108, bottom: py + 26 };
                DrawTextW(mem, crate::wide(&lbl).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
            }
        } else {
            let hint = t!("Перетащите мышью для выбора области · Esc отмена", "Drag to select region · Esc to cancel", tr: "Bölge seçmek için sürükle · Esc iptal", tw: "拖曳滑鼠選取區域 · 按 Esc 取消");
            let pw = 320;
            let ph = 36;
            let px = (s.w - pw) / 2;
            let py = 28;
            crate::fill_round(mem, px as f32, py as f32, pw as f32, ph as f32, 10.0, rgb(24, 24, 30), 0.9);
            SelectObject(mem, s.font);
            SetBkMode(mem, TRANSPARENT as i32);
            SetTextColor(mem, rgb(245, 245, 250));
            let mut tr = RECT { left: px, top: py, right: px + pw, bottom: py + ph };
            DrawTextW(mem, crate::wide(hint).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
        }

        SelectObject(src, os);
        DeleteDC(src);
        BitBlt(wdc, 0, 0, s.w, s.h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, ob);
        DeleteObject(buf);
        DeleteDC(mem);
    });
    EndPaint(hw, &ps);
}

unsafe extern "system" fn region_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => paint(hw),
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            RS.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() && let Some(s) = g.as_mut() {
                    s.dragging = true;
                    s.start = (x, y);
                    s.cur = (x, y);
                }
            });
            SetCapture(hw);
            InvalidateRect(hw, null(), 0);
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let redraw = RS.with(|cell| {
                let Ok(mut g) = cell.try_borrow_mut() else { return false };
                let Some(s) = g.as_mut() else { return false };
                if s.dragging {
                    s.cur = (x, y);
                    true
                } else {
                    false
                }
            });
            if redraw {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            ReleaseCapture();
            let picked = RS.with(|cell| {
                let Ok(mut g) = cell.try_borrow_mut() else { return false };
                let Some(s) = g.as_mut() else { return false };
                if !s.dragging {
                    return false;
                }
                s.dragging = false;
                s.cur = (x, y);
                let (l, t, r, b) = norm_rect(s.start, s.cur);
                if r - l >= 64 && b - t >= 64 {
                    let abs_r = (l + s.vx, t + s.vy, r + s.vx, b + s.vy);
                    let bounds = (s.vx, s.vy, s.vx + s.w, s.vy + s.h);
                    s.chosen = Some(plan::grow(abs_r, bounds));
                    true
                } else {
                    false
                }
            });
            if picked {
                DestroyWindow(hw);
            } else {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_CAPTURECHANGED => {
            RS.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() && let Some(s) = g.as_mut() {
                    s.dragging = false;
                }
            });
        }
        WM_RBUTTONDOWN => {
            DestroyWindow(hw);
        }
        WM_KEYDOWN if wp as u16 == VK_ESCAPE => {
            DestroyWindow(hw);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hw, msg, wp, lp),
    }
    0
}
