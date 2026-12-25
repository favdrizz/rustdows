//! rs-wallpaper: video and built-in animated wallpapers behind the desktop icons, one window per display.
//! Uses `frame-rust`'s 3-mode desktop hierarchy embedding (Win11 24H2 Raised Desktop `Progman` child behind
//! `SHELLDLL_DefView`, Win10/23H2 classic sibling `WorkerW`, and `rust-explorer` child `WorkerW` fallback).
//! `rust-settings` writes what to play; the player follows the file and exits once nothing is chosen.
#![windows_subsystem = "windows"]

mod scenes;

use std::{cell::RefCell, ptr::null, ptr::null_mut, time::SystemTime};
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};
use windows_core::{BSTR, Interface, implement};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute}, Gdi::*},
    System::{LibraryLoader::GetModuleHandleW, Threading::{CreateMutexW, GetCurrentThreadId}},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use rustdows_common::live_wallpaper::{self, Display, Live, displays, fill_crop};

/// The video's size is known: the crop can be set.
const WM_LOADED: u32 = WM_APP + 1;
const TIMER_POLL: usize = 1;
const WS_EX_NOREDIRECTIONBITMAP_FLAG: isize = 0x0020_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[implement(IMFMediaEngineNotify)]
struct Notify(u32);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, p1: usize, p2: u32) -> windows_core::Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32 {
            unsafe { PostThreadMessageW(self.0, WM_LOADED, 0, 0) };
        } else if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            eprintln!("playback error {p1} {p2:#x}");
        }
        Ok(())
    }
}

/// Resolved desktop host parent and optional Z-order sibling (`SHELLDLL_DefView` on Win11 24H2 Raised Desktop).
#[derive(Clone, Copy)]
struct EmbedTarget {
    parent: HWND,
    insert_after: Option<HWND>,
}

/// Probes the live Windows 10 / Windows 11 24H2+ / `rust-explorer` desktop hierarchy (ported from `frame-rust/desktop-host`).
fn host() -> Option<EmbedTarget> {
    unsafe {
        let (progman, worker, defview_cls) = (wide("Progman"), wide("WorkerW"), wide("SHELLDLL_DefView"));
        let p = FindWindowW(progman.as_ptr(), null());
        if p.is_null() {
            return None;
        }
        SendMessageTimeoutW(p, 0x052C, 0xD, 1, SMTO_ABORTIFHUNG, 1000, null_mut());
        SendMessageTimeoutW(p, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, null_mut());

        let ex_style = GetWindowLongPtrW(p, GWL_EXSTYLE);
        let child_defview = FindWindowExW(p, null_mut(), defview_cls.as_ptr(), null());
        let child_worker = FindWindowExW(p, null_mut(), worker.as_ptr(), null());

        // Mode 1: Windows 11 24H2+ Raised Desktop (`Progman` owns `SHELLDLL_DefView` directly with `WS_EX_NOREDIRECTIONBITMAP`).
        if !child_defview.is_null() && ((ex_style & WS_EX_NOREDIRECTIONBITMAP_FLAG) != 0 || !child_worker.is_null()) {
            return Some(EmbedTarget { parent: p, insert_after: Some(child_defview) });
        }

        // Mode 2: Windows 10 / Windows 11 <=23H2 classic sibling top-level `WorkerW` behind the `SHELLDLL_DefView` owner.
        unsafe extern "system" fn find_classic(w: HWND, out: LPARAM) -> i32 {
            unsafe {
                let view = wide("SHELLDLL_DefView");
                if FindWindowExW(w, null_mut(), view.as_ptr(), null()).is_null() {
                    return 1;
                }
                *(out as *mut HWND) = FindWindowExW(null_mut(), w, wide("WorkerW").as_ptr(), null());
                0
            }
        }
        let mut classic: HWND = null_mut();
        EnumWindows(Some(find_classic), &mut classic as *mut _ as LPARAM);
        if !classic.is_null() {
            return Some(EmbedTarget { parent: classic, insert_after: None });
        }

        // Mode 3: `rust-explorer --desktop` or 24H2 with hidden desktop icons (direct child `WorkerW` under `Progman`).
        if !child_worker.is_null() {
            return Some(EmbedTarget { parent: child_worker, insert_after: None });
        }

        (!child_defview.is_null()).then_some(EmbedTarget { parent: p, insert_after: Some(child_defview) })
    }
}

/// What hides the desktop: the screen of every maximized window and the rectangle of a fullscreen window in front.
fn covering() -> Vec<(i32, i32, i32, i32)> {
    fn shown(w: HWND) -> bool {
        let mut cloaked = 0u32;
        unsafe {
            DwmGetWindowAttribute(w, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
            IsWindowVisible(w) != 0 && IsIconic(w) == 0 && cloaked == 0
        }
    }
    unsafe extern "system" fn maximized(w: HWND, out: LPARAM) -> i32 {
        unsafe {
            if IsZoomed(w) != 0 && shown(w) {
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi) != 0 {
                    let r = mi.rcMonitor;
                    (*(out as *mut Vec<(i32, i32, i32, i32)>)).push((r.left, r.top, r.right, r.bottom));
                }
            }
            1
        }
    }
    let mut v: Vec<(i32, i32, i32, i32)> = vec![];
    unsafe {
        EnumWindows(Some(maximized), &mut v as *mut _ as LPARAM);
        let w = GetForegroundWindow();
        let mut name = [0u16; 64];
        let n = GetClassNameW(w, name.as_mut_ptr(), 64).max(0) as usize;
        let desktop = ["Progman", "WorkerW", "Shell_TrayWnd"].contains(&String::from_utf16_lossy(&name[..n]).as_str());
        let mut r: RECT = std::mem::zeroed();
        if !desktop && shown(w) && GetWindowRect(w, &mut r) != 0 {
            v.push((r.left, r.top, r.right, r.bottom));
        }
    }
    v
}

fn covers(w: (i32, i32, i32, i32), d: (i32, i32, i32, i32)) -> bool {
    w.0 <= d.0 && w.1 <= d.1 && w.2 >= d.2 && w.3 >= d.3
}

enum Kind {
    Video(IMFMediaEngine),
    Scene(scenes::SceneState),
}

struct Surface {
    hwnd: HWND,
    display: Display,
    video: String,
    kind: Kind,
}

thread_local! {
    static SURFACES: RefCell<Vec<Surface>> = const { RefCell::new(Vec::new()) };
}

impl Surface {
    fn new(target: EmbedTarget, display: Display, video: String) -> windows_core::Result<Surface> {
        let (l, t, r, b) = display.rect;
        let (w, h) = (r - l, b - t);
        unsafe {
            let mut at = POINT { x: l, y: t };
            ScreenToClient(target.parent, &mut at);
            let class = wide("RustdowsWallpaper");
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_CHILD | WS_VISIBLE,
                at.x,
                at.y,
                w,
                h,
                target.parent,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if hwnd.is_null() {
                return Err(windows_core::Error::from_thread());
            }
            if let Some(after) = target.insert_after {
                SetWindowPos(hwnd, after, at.x, at.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }

            if let Some(scene_id) = scenes::parse_scene_id(&video) {
                let state = scenes::SceneState::new(scene_id, w, h);
                return Ok(Surface { hwnd, display, video, kind: Kind::Scene(state) });
            }

            let made = (|| {
                let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
                let mut attrs = None;
                MFCreateAttributes(&mut attrs, 2)?;
                let attrs: IMFAttributes = attrs.ok_or_else(windows_core::Error::empty)?;
                let notify: IMFMediaEngineNotify = Notify(GetCurrentThreadId()).into();
                attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
                attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, hwnd as usize as u64)?;
                let engine = factory.CreateInstance(0, &attrs)?;
                engine.SetLoop(true)?;
                engine.SetAutoPlay(true)?;
                engine.SetSource(&BSTR::from(video.as_str()))?;
                Ok::<_, windows_core::Error>(engine)
            })();
            match made {
                Ok(engine) => Ok(Surface { hwnd, display, video, kind: Kind::Video(engine) }),
                Err(e) => {
                    DestroyWindow(hwnd);
                    Err(e)
                }
            }
        }
    }

    /// `sound`: the same video on two displays must be heard once.
    fn apply(&mut self, live: &Live, sound: bool) {
        match &mut self.kind {
            Kind::Scene(st) => {
                st.set_speed_pct(live.speed);
                unsafe { InvalidateRect(self.hwnd, null(), 0) };
            }
            Kind::Video(e) => {
                let rate = live.speed as f64 / 100.0;
                unsafe {
                    let _ = e.SetMuted(!sound || live.volume == 0);
                    let _ = e.SetVolume(live.volume as f64 / 100.0);
                    let _ = e.SetDefaultPlaybackRate(rate);
                    let _ = e.SetPlaybackRate(rate);
                    let (mut vw, mut vh) = (0u32, 0u32);
                    if e.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)).is_err() || vw == 0 || vh == 0 {
                        return;
                    }
                    let (l, t, r, b) = self.display.rect;
                    let (x, y, w, h) = if live.fit { (0, 0, vw as i32, vh as i32) } else { fill_crop(vw as i32, vh as i32, r - l, b - t) };
                    let src = MFVideoNormalizedRect { left: x as f32 / vw as f32, top: y as f32 / vh as f32, right: (x + w) as f32 / vw as f32, bottom: (y + h) as f32 / vh as f32 };
                    let dst = windows::Win32::Foundation::RECT { left: 0, top: 0, right: r - l, bottom: b - t };
                    if let Ok(ex) = e.cast::<IMFMediaEngineEx>() {
                        let _ = ex.UpdateVideoStream(Some(&src), Some(&dst), Some(&MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 }));
                    }
                }
            }
        }
    }

    fn pause(&mut self, on: bool) {
        match &mut self.kind {
            Kind::Scene(st) => st.set_paused(on),
            Kind::Video(e) => unsafe {
                if e.IsPaused().as_bool() != on {
                    let _ = if on { e.Pause() } else { e.Play() };
                }
            },
        }
    }

}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if let Kind::Video(e) = &self.kind {
                let _ = e.Shutdown();
            }
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let painted = SURFACES.with(|cell| {
                let list = cell.borrow();
                let Some(s) = list.iter().find(|s| s.hwnd == hwnd) else { return false };
                let Kind::Scene(st) = &s.kind else { return false };
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    st.paint(hdc, rc.right - rc.left, rc.bottom - rc.top);
                    EndPaint(hwnd, &ps);
                }
                true
            });
            if painted { 0 } else { unsafe { DefWindowProcW(hwnd, msg, wp, lp) } }
        }
        m if m == rustdows_common::vsync::WM_APP_VSYNC => {
            if wp == 0 {
                rustdows_common::vsync::ack(0);
                SURFACES.with(|cell| {
                    if let Ok(mut list) = cell.try_borrow_mut() {
                        for s in list.iter_mut() {
                            let h = s.hwnd;
                            if let Kind::Scene(st) = &mut s.kind {
                                st.tick(h);
                            }
                        }
                    }
                });
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn modified() -> Option<SystemTime> {
    std::fs::metadata(live_wallpaper::file()?).and_then(|m| m.modified()).ok()
}

/// Makes the windows match the settings and the displays. true = something was made or removed.
fn sync(surfaces: &mut Vec<Surface>, live: &Live) -> bool {
    let want: Vec<(Display, String)> = displays().into_iter().filter_map(|d| live.video_for(&d.key).map(|v| (d.clone(), v.to_string()))).collect();
    let before = surfaces.len();
    surfaces.retain(|s| unsafe { IsWindow(s.hwnd) != 0 } && want.iter().any(|(d, v)| *d == s.display && *v == s.video));
    let mut changed = surfaces.len() != before;
    let missing: Vec<_> = want.into_iter().filter(|(d, _)| !surfaces.iter().any(|s| s.display == *d)).collect();
    if missing.is_empty() {
        return changed;
    }
    let Some(target) = host() else { return changed };
    for (d, v) in missing {
        match Surface::new(target, d, v) {
            Ok(s) => {
                surfaces.push(s);
                changed = true;
            }
            Err(e) => eprintln!("player: {e}"),
        }
    }
    changed
}

fn apply_all(surfaces: &mut [Surface], live: &Live) {
    let videos: Vec<String> = surfaces.iter().map(|s| s.video.clone()).collect();
    for (i, s) in surfaces.iter_mut().enumerate() {
        let first_occurrence = !videos[..i].contains(&s.video);
        s.apply(live, first_occurrence);
    }
}

fn main() -> windows_core::Result<()> {
    unsafe {
        let name = wide(r"Local\RustdowsWallpaper");
        CreateMutexW(null(), 0, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        let (mut live, mut stamp) = (Live::load(), modified());
        if !live_wallpaper::should_run_player(live.active(), live_wallpaper::wallpaper_engine_running()) {
            return Ok(());
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let class = wide("RustdowsWallpaper");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: class.as_ptr(),
            hbrBackground: GetStockObject(BLACK_BRUSH) as _,
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let mut anim_hwnd: HWND = null_mut();
        let poll_timer_id = SetTimer(null_mut(), TIMER_POLL, 500, None);
        let mut m: MSG = std::mem::zeroed();
        PostThreadMessageW(GetCurrentThreadId(), WM_TIMER, poll_timer_id, 0);

        while rustdows_common::msg::next(&mut m) {
            match m.message {
                WM_TIMER if m.hwnd.is_null() => {
                    let now = modified();
                    let edited = now != stamp;
                    if edited {
                        (live, stamp) = (Live::load(), now);
                    }
                    if !live_wallpaper::should_run_player(live.active(), live_wallpaper::wallpaper_engine_running()) {
                        break;
                    }
                    let front = covering();
                    let game = rustdows_common::eco::game_on();
                    // Animated scenes share the native VSync pacer: one slot on the first running scene window.
                    let scene: HWND = SURFACES.with(|cell| {
                        let mut list = cell.borrow_mut();
                        if sync(&mut list, &live) || edited {
                            apply_all(&mut list, &live);
                        }
                        for s in list.iter_mut() {
                            s.pause(live.pause && (game || front.iter().any(|&w| covers(w, s.display.rect))));
                        }
                        list.iter().find_map(|s| match &s.kind {
                            Kind::Scene(st) if !st.paused => Some(s.hwnd),
                            _ => None,
                        })
                    }).unwrap_or(null_mut());
                    if scene != anim_hwnd && !anim_hwnd.is_null() {
                        rustdows_common::vsync::cancel(0);
                    }
                    if !scene.is_null() {
                        // Re-request every poll: cheap while active, and it wakes the slot again if a post failed.
                        rustdows_common::vsync::request(scene, 0);
                    }
                    anim_hwnd = scene;
                }
                WM_LOADED if m.hwnd.is_null() => {
                    SURFACES.with(|cell| apply_all(&mut cell.borrow_mut(), &live));
                }
                _ => {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        if !anim_hwnd.is_null() {
            rustdows_common::vsync::cancel(0);
        }
        rustdows_common::vsync::stop();
        SURFACES.with(|cell| cell.borrow_mut().clear());
        MFShutdown()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_window_over_the_whole_display_pauses_it() {
        let screen = (0, 0, 1920, 1080);
        assert!(super::covers((0, 0, 1920, 1080), screen));
        assert!(super::covers((-8, -8, 1928, 1088), screen));
        assert!(!super::covers((0, 0, 1920, 1032), screen));
        assert!(!super::covers((1920, 0, 3840, 1080), screen));
    }
}
