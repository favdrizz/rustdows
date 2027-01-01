//! rs-wallpaper: video and built-in animated wallpapers behind the desktop icons, one window per display.
//! Uses `frame-rust`'s 3-mode desktop hierarchy embedding (Win11 24H2+ Raised Desktop `Progman` child behind
//! `SHELLDLL_DefView`, Win10/23H2 classic sibling `WorkerW`, and `rust-explorer` child `WorkerW` fallback).
//! Runs with zero static `mfplat.dll` import so Windows N/KN and stripped gaming ISOs still render all 6
//! built-in animated scenes cleanly. Supports `--player`, `--ui` (standalone FrameRust gallery), and legacy no-arg mode.
#![windows_subsystem = "windows"]

mod scenes;
mod ui;

use std::{cell::RefCell, ffi::c_void, ptr::null, ptr::null_mut, time::SystemTime};
use rustdows_common::live_wallpaper::{self, Display, Live, displays, fill_crop};
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};
use windows_core::{BSTR, Interface, implement};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, FreeLibrary, GetLastError, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute}, Gdi::*},
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        Threading::{CreateMutexW, GetCurrentThreadId},
    },
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

/// The video's size is known: the crop can be set.
const WM_LOADED: u32 = WM_APP + 1;
const TIMER_POLL: usize = 1;
const POLL_MS: u32 = 250;
const WS_EX_NOREDIRECTIONBITMAP_FLAG: isize = 0x0020_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunMode {
    Player,
    Ui,
}

fn resolve_run_mode(args: &[String], live_active: bool, we_running: bool) -> RunMode {
    if args.iter().any(|a| a.eq_ignore_ascii_case("--ui") || a.eq_ignore_ascii_case("-ui")) {
        return RunMode::Ui;
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case("--player") || a.eq_ignore_ascii_case("-player")) {
        return RunMode::Player;
    }
    // Legacy no-arg launch stays headless when live wallpaper is configured or Wallpaper Engine is running
    // (avoiding surprising login popups); double-clicking with nothing configured opens the gallery UI.
    if live_active || we_running {
        RunMode::Player
    } else {
        RunMode::Ui
    }
}

/// Child window extended style: `Kind::Scene` needs `WS_EX_LAYERED` so DWM allocates a GDI redirection surface
/// under Win11 24H2+ Raised Desktop `Progman` (`WS_EX_NOREDIRECTIONBITMAP`). `Kind::Video` stays unlayered for MF.
fn surface_ex_style(is_scene: bool) -> u32 {
    let base = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    if is_scene { base | WS_EX_LAYERED } else { base }
}

/// Lazily loaded `mfplat.dll` entrypoints so `rs-wallpaper.exe` has zero static Media Foundation import.
struct MfApi {
    module: HMODULE,
    shutdown: unsafe extern "system" fn() -> i32,
    create_attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> i32,
    started: bool,
}

impl MfApi {
    fn load() -> windows_core::Result<Self> {
        type StartupFn = unsafe extern "system" fn(u32, u32) -> i32;
        type ShutdownFn = unsafe extern "system" fn() -> i32;
        type CreateAttrsFn = unsafe extern "system" fn(*mut *mut c_void, u32) -> i32;
        unsafe {
            let dll = wide("mfplat.dll");
            let module = LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return Err(windows_core::Error::from_thread());
            }
            let (Some(su), Some(sd), Some(ca)) = (
                GetProcAddress(module, c"MFStartup".as_ptr().cast()),
                GetProcAddress(module, c"MFShutdown".as_ptr().cast()),
                GetProcAddress(module, c"MFCreateAttributes".as_ptr().cast()),
            ) else {
                FreeLibrary(module);
                return Err(windows_core::Error::from_hresult(windows_core::HRESULT(0x8007_007F_u32 as i32)));
            };
            let startup: StartupFn = std::mem::transmute(su);
            let shutdown: ShutdownFn = std::mem::transmute(sd);
            let create_attributes: CreateAttrsFn = std::mem::transmute(ca);
            let hr = startup(MF_VERSION, MFSTARTUP_FULL);
            if hr < 0 {
                FreeLibrary(module);
                return Err(windows_core::Error::from_hresult(windows_core::HRESULT(hr)));
            }
            Ok(Self { module, shutdown, create_attributes, started: true })
        }
    }

    fn create_attributes(&self, init_size: u32) -> windows_core::Result<IMFAttributes> {
        let mut raw: *mut c_void = null_mut();
        let hr = unsafe { (self.create_attributes)(&mut raw, init_size) };
        if hr < 0 || raw.is_null() {
            return Err(windows_core::Error::from_hresult(windows_core::HRESULT(hr)));
        }
        Ok(unsafe { IMFAttributes::from_raw(raw) })
    }
}

impl Drop for MfApi {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                let _ = (self.shutdown)();
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
        }
    }
}

thread_local! {
    static MF_API: RefCell<Option<MfApi>> = const { RefCell::new(None) };
    static SURFACES: RefCell<Vec<Surface>> = const { RefCell::new(Vec::new()) };
    static PLAYER_STATE: RefCell<(Live, Option<SystemTime>, HWND)> = RefCell::new((Live::default(), None, null_mut()));
}

fn mf_create_attributes(init_size: u32) -> windows_core::Result<IMFAttributes> {
    MF_API.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(MfApi::load()?);
        }
        slot.as_ref().unwrap().create_attributes(init_size)
    })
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

/// Resolved desktop host parent and optional Z-order sibling (`SHELLDLL_DefView` on Win11 24H2+ Raised Desktop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EmbedTarget {
    parent: HWND,
    insert_after: Option<HWND>,
}

/// Snapshot of one top-level `Progman` window and its related desktop child/sibling handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostCandidate {
    progman: usize,
    is_rs_desktop: bool,
    visible: bool,
    ex_noredir: bool,
    child_defview: usize,
    child_worker: usize,
    classic_worker: usize,
}

/// Pure host selector: prefers visible `rs-desktop` first, then other visible `Progman` windows,
/// skipping empty stubs. Embeds behind `SHELLDLL_DefView` whenever `Progman` owns it directly
/// (both `rs-desktop` and Win11 24H2+/26H2 regardless of `WS_EX_NOREDIRECTIONBITMAP`), falling back
/// to classic sibling `WorkerW` or child `WorkerW`.
fn pick_host_candidate(cands: &[HostCandidate]) -> Option<EmbedTarget> {
    let target_from = |c: &HostCandidate| -> Option<EmbedTarget> {
        if c.child_defview != 0 {
            return Some(EmbedTarget { parent: c.progman as HWND, insert_after: Some(c.child_defview as HWND) });
        }
        if c.is_rs_desktop && c.child_worker != 0 {
            return Some(EmbedTarget { parent: c.child_worker as HWND, insert_after: None });
        }
        if c.classic_worker != 0 {
            return Some(EmbedTarget { parent: c.classic_worker as HWND, insert_after: None });
        }
        if c.child_worker != 0 {
            return Some(EmbedTarget { parent: c.child_worker as HWND, insert_after: None });
        }
        None
    };

    if let Some(c) = cands.iter().find(|c| c.visible && c.is_rs_desktop && (c.child_defview != 0 || c.child_worker != 0)) {
        return target_from(c);
    }
    if let Some(t) = cands.iter().filter(|c| c.visible).find_map(target_from) {
        return Some(t);
    }
    cands.iter().find_map(target_from)
}

unsafe fn window_class_is(hwnd: HWND, expected: &str) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n]).eq_ignore_ascii_case(expected)
}

unsafe fn window_text_string(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Enumerates all top-level `Progman` windows (avoiding dual-`Progman` collisions between `rs-desktop`
/// and an empty Explorer stub) and selects the best desktop wallpaper host.
fn host(send_spawn: bool) -> Option<EmbedTarget> {
    unsafe {
        unsafe extern "system" fn collect_progman(w: HWND, out: LPARAM) -> i32 {
            unsafe {
                if window_class_is(w, "Progman") {
                    (*(out as *mut Vec<HWND>)).push(w);
                }
                1
            }
        }
        unsafe extern "system" fn find_classic(w: HWND, out: LPARAM) -> i32 {
            unsafe {
                // Only classic sibling WorkerW hosting SHELLDLL_DefView counts (never Progman or tiny utility WorkerWs).
                if !window_class_is(w, "WorkerW") || window_text_string(w).eq_ignore_ascii_case("rs-desktop") {
                    return 1;
                }
                let view = wide("SHELLDLL_DefView");
                if FindWindowExW(w, null_mut(), view.as_ptr(), null()).is_null() {
                    return 1;
                }
                let worker_cls = wide("WorkerW");
                let mut cur = w;
                loop {
                    cur = FindWindowExW(null_mut(), cur, worker_cls.as_ptr(), null());
                    if cur.is_null() {
                        break;
                    }
                    let mut rc: RECT = std::mem::zeroed();
                    if GetWindowRect(cur, &mut rc) != 0 && (rc.right - rc.left) >= 320 && (rc.bottom - rc.top) >= 240 {
                        *(out as *mut HWND) = cur;
                        return 0;
                    }
                }
                1
            }
        }

        let mut progmans: Vec<HWND> = Vec::new();
        EnumWindows(Some(collect_progman), &mut progmans as *mut _ as LPARAM);
        if progmans.is_empty() {
            return None;
        }
        let (worker_cls, defview_cls) = (wide("WorkerW"), wide("SHELLDLL_DefView"));
        let mut cands = Vec::with_capacity(progmans.len());
        for p in progmans {
            let is_rs_desktop = window_text_string(p).eq_ignore_ascii_case("rs-desktop");
            let visible = IsWindowVisible(p) != 0;
            if send_spawn {
                // Also wake rs-desktop so it spawns WorkerW and runs its check_live compositor timer.
                SendMessageTimeoutW(p, 0x052C, 0xD, 1, SMTO_ABORTIFHUNG, 1000, null_mut());
                SendMessageTimeoutW(p, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, null_mut());
            }
            let ex_noredir = (GetWindowLongPtrW(p, GWL_EXSTYLE) & WS_EX_NOREDIRECTIONBITMAP_FLAG) != 0;
            let child_defview = FindWindowExW(p, null_mut(), defview_cls.as_ptr(), null());
            let child_worker = FindWindowExW(p, null_mut(), worker_cls.as_ptr(), null());
            let mut classic: HWND = null_mut();
            if !is_rs_desktop && child_defview.is_null() {
                EnumWindows(Some(find_classic), &mut classic as *mut _ as LPARAM);
            }
            cands.push(HostCandidate {
                progman: p as usize,
                is_rs_desktop,
                visible,
                ex_noredir,
                child_defview: child_defview as usize,
                child_worker: child_worker as usize,
                classic_worker: classic as usize,
            });
        }
        pick_host_candidate(&cands)
    }
}

/// Returns true if `hwnd` appears anywhere behind `after` in the sibling Z-order chain.
unsafe fn is_behind(hwnd: HWND, after: HWND) -> bool {
    let mut cur = unsafe { GetWindow(after, GW_HWNDNEXT) };
    while !cur.is_null() {
        if cur == hwnd {
            return true;
        }
        cur = unsafe { GetWindow(cur, GW_HWNDNEXT) };
    }
    false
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
    parent: HWND,
    display: Display,
    video: String,
    kind: Kind,
}

impl Surface {
    fn new(target: EmbedTarget, display: Display, video: String) -> windows_core::Result<Surface> {
        let (l, t, r, b) = display.rect;
        let (w, h) = (r - l, b - t);
        let scene_id = scenes::parse_scene_id(&video);
        let is_scene = scene_id.is_some();
        unsafe {
            let mut at = POINT { x: l, y: t };
            ScreenToClient(target.parent, &mut at);
            let class = wide("RustdowsWallpaper");
            let hwnd = CreateWindowExW(
                surface_ex_style(is_scene),
                class.as_ptr(),
                null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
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
            if is_scene {
                // Required so Win11 24H2+ Raised Desktop (`WS_EX_NOREDIRECTIONBITMAP`) allocates a bitmap for GDI paint.
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }
            if let Some(after) = target.insert_after {
                SetWindowPos(hwnd, after, at.x, at.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            } else {
                ShowWindow(target.parent, SW_SHOWNA);
            }

            if let Some(id) = scene_id {
                let state = scenes::SceneState::new(id, w, h);
                InvalidateRect(hwnd, null(), 0);
                return Ok(Surface { hwnd, parent: target.parent, display, video, kind: Kind::Scene(state) });
            }

            let made = (|| {
                let attrs = mf_create_attributes(2)?;
                let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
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
                Ok(engine) => Ok(Surface { hwnd, parent: target.parent, display, video, kind: Kind::Video(engine) }),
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
                let Ok(list) = cell.try_borrow() else { return false };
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

/// Makes the windows match the settings, displays, and live desktop host. Returns `(changed, new_scene_hwnds)`.
fn sync(surfaces: &mut Vec<Surface>, live: &Live) -> (bool, Vec<HWND>) {
    let want: Vec<(Display, String)> = displays().into_iter().filter_map(|d| live.video_for(&d.key).map(|v| (d.clone(), v.to_string()))).collect();
    let probe = host(false);
    let mut changed = false;
    let mut fresh_scenes = Vec::new();
    // Hot-swap animated scenes in place to avoid DestroyWindow/CreateWindowExW flicker and VSync gaps.
    for s in surfaces.iter_mut() {
        if (unsafe { IsWindow(s.hwnd) == 0 }) || probe.is_some_and(|t| s.parent != t.parent) {
            continue;
        }
        if let Some((_, new_video)) = want.iter().find(|(d, _)| *d == s.display) {
            if *new_video != s.video
                && matches!(s.kind, Kind::Scene(_))
                && let Some(new_id) = scenes::parse_scene_id(new_video)
            {
                let (l, t, r, b) = s.display.rect;
                s.video = new_video.clone();
                s.kind = Kind::Scene(scenes::SceneState::new(new_id, r - l, b - t));
                changed = true;
                fresh_scenes.push(s.hwnd);
            }
        }
    }
    let before = surfaces.len();
    surfaces.retain(|s| {
        (unsafe { IsWindow(s.hwnd) != 0 })
            && want.iter().any(|(d, v)| *d == s.display && *v == s.video)
            && probe.is_none_or(|t| s.parent == t.parent)
    });
    if let Some(target) = probe {
        if let Some(after) = target.insert_after {
            for s in surfaces.iter() {
                unsafe {
                    if !is_behind(s.hwnd, after) {
                        SetWindowPos(s.hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                }
            }
        }
    }
    changed |= surfaces.len() != before;
    let missing: Vec<_> = want.into_iter().filter(|(d, _)| !surfaces.iter().any(|s| s.display == *d)).collect();
    if missing.is_empty() {
        return (changed, fresh_scenes);
    }
    let Some(target) = host(true).or(probe) else { return (changed, fresh_scenes) };
    let mut created_any = false;
    for (d, v) in missing {
        match Surface::new(target, d, v) {
            Ok(s) => {
                if matches!(s.kind, Kind::Scene(_)) {
                    fresh_scenes.push(s.hwnd);
                }
                surfaces.push(s);
                changed = true;
                created_any = true;
            }
            Err(e) => eprintln!("player: {e}"),
        }
    }
    if created_any && unsafe { window_text_string(target.parent).eq_ignore_ascii_case("rs-desktop") } {
        unsafe { SendMessageTimeoutW(target.parent, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 200, null_mut()) };
    }
    (changed, fresh_scenes)
}

fn apply_all(surfaces: &mut [Surface], live: &Live) {
    let videos: Vec<String> = surfaces.iter().map(|s| s.video.clone()).collect();
    for (i, s) in surfaces.iter_mut().enumerate() {
        let first_occurrence = !videos[..i].contains(&s.video);
        s.apply(live, first_occurrence);
    }
}

fn poll_player(force_reload: bool) {
    let (live, anim_hwnd) = PLAYER_STATE.with(|st| {
        let mut s = st.borrow_mut();
        let now = modified();
        let edited = force_reload || now != s.1;
        if edited {
            s.0 = Live::load();
            s.1 = now;
        }
        (s.0.clone(), s.2)
    });
    if live_wallpaper::external_frame_rust_playing() {
        live_wallpaper::off();
        unsafe { PostQuitMessage(0) };
        return;
    }
    if !live_wallpaper::should_run_player_ext(live.active(), live_wallpaper::wallpaper_engine_running(), false) {
        unsafe { PostQuitMessage(0) };
        return;
    }
    let front = covering();
    let game = rustdows_common::eco::game_on();
    // Animated scenes share the native VSync pacer: one slot on the first running scene window.
    let (scene, fresh_scenes): (HWND, Vec<HWND>) = SURFACES.with(|cell| {
        let mut list = cell.borrow_mut();
        let (changed, fresh) = sync(&mut list, &live);
        if changed || force_reload {
            apply_all(&mut list, &live);
        }
        for s in list.iter_mut() {
            s.pause(live.pause && (game || front.iter().any(|&w| covers(w, s.display.rect))));
        }
        let active_scene = list
            .iter()
            .find_map(|s| match &s.kind {
                Kind::Scene(st) if !st.paused => Some(s.hwnd),
                _ => None,
            })
            .unwrap_or(null_mut());
        (active_scene, fresh)
    });
    // Trigger immediate first paint outside SURFACES borrow_mut to avoid re-entrant WM_PAINT borrows.
    for h in fresh_scenes {
        unsafe {
            InvalidateRect(h, null(), 0);
            UpdateWindow(h);
        }
    }
    if scene != anim_hwnd && !anim_hwnd.is_null() {
        rustdows_common::vsync::cancel(0);
    }
    if !scene.is_null() {
        rustdows_common::vsync::request(scene, 0);
    }
    PLAYER_STATE.with(|st| st.borrow_mut().2 = scene);
}

unsafe extern "system" fn ctl_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp == TIMER_POLL => {
            poll_player(false);
            0
        }
        m if m == live_wallpaper::WM_PLAYER_RELOAD => {
            poll_player(true);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn run_player() -> windows_core::Result<()> {
    unsafe {
        let name = wide(r"Local\RustdowsWallpaper");
        CreateMutexW(null(), 0, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        let (live, stamp) = (Live::load(), modified());
        if !live_wallpaper::should_run_player_ext(
            live.active(),
            live_wallpaper::wallpaper_engine_running(),
            live_wallpaper::external_frame_rust_playing(),
        ) {
            return Ok(());
        }
        PLAYER_STATE.with(|st| *st.borrow_mut() = (live, stamp, null_mut()));
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;

        let hinst = GetModuleHandleW(null());
        let class = wide("RustdowsWallpaper");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            hbrBackground: GetStockObject(BLACK_BRUSH) as _,
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let ctl_class = wide(live_wallpaper::PLAYER_CTL_CLASS);
        let cwc = WNDCLASSW {
            lpfnWndProc: Some(ctl_wnd_proc),
            hInstance: hinst,
            lpszClassName: ctl_class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&cwc);
        let ctl_hwnd = CreateWindowExW(0, ctl_class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null());
        if !ctl_hwnd.is_null() {
            let _ = ChangeWindowMessageFilterEx(ctl_hwnd, live_wallpaper::WM_PLAYER_RELOAD, MSGFLT_ALLOW, null_mut());
            SetTimer(ctl_hwnd, TIMER_POLL, POLL_MS, None);
        }

        poll_player(true);
        let mut m: MSG = std::mem::zeroed();
        while rustdows_common::msg::next(&mut m) {
            if m.message == WM_LOADED && m.hwnd.is_null() {
                let live = PLAYER_STATE.with(|st| st.borrow().0.clone());
                SURFACES.with(|cell| apply_all(&mut cell.borrow_mut(), &live));
            } else {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        let anim_hwnd = PLAYER_STATE.with(|st| st.borrow().2);
        if !anim_hwnd.is_null() {
            rustdows_common::vsync::cancel(0);
        }
        rustdows_common::vsync::stop();
        if !ctl_hwnd.is_null() {
            KillTimer(ctl_hwnd, TIMER_POLL);
            DestroyWindow(ctl_hwnd);
        }
        SURFACES.with(|cell| cell.borrow_mut().clear());
        // Drop lazy Media Foundation handle only after every IMFMediaEngine has shut down.
        MF_API.with(|cell| *cell.borrow_mut() = None);
    }
    Ok(())
}

fn main() -> windows_core::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = resolve_run_mode(&args, Live::load().active(), live_wallpaper::wallpaper_engine_running());
    match mode {
        RunMode::Ui => ui::run_ui(),
        RunMode::Player => run_player(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_window_over_the_whole_display_pauses_it() {
        let screen = (0, 0, 1920, 1080);
        assert!(super::covers((0, 0, 1920, 1080), screen));
        assert!(super::covers((-8, -8, 1928, 1088), screen));
        assert!(!super::covers((0, 0, 1920, 1032), screen));
        assert!(!super::covers((1920, 0, 3840, 1080), screen));
    }

    #[test]
    fn cli_mode_routes_player_ui_and_legacy_autostart() {
        assert_eq!(resolve_run_mode(&["--ui".into()], true, true), RunMode::Ui);
        assert_eq!(resolve_run_mode(&["--ui".into(), "--unelevated".into()], true, true), RunMode::Ui);
        assert_eq!(resolve_run_mode(&["--player".into()], false, false), RunMode::Player);
        assert_eq!(resolve_run_mode(&[], true, false), RunMode::Player);
        assert_eq!(resolve_run_mode(&[], true, true), RunMode::Player);
        assert_eq!(resolve_run_mode(&[], false, false), RunMode::Ui);
    }

    #[test]
    fn select_host_prefers_rs_desktop_worker_and_handles_24h2_and_classic() {
        let empty = HostCandidate {
            progman: 0x204CA,
            is_rs_desktop: false,
            visible: true,
            ex_noredir: false,
            child_defview: 0,
            child_worker: 0,
            classic_worker: 0,
        };
        // rs-desktop owning SHELLDLL_DefView embeds directly behind DefView (above child WorkerW static bg).
        let rs_desktop = HostCandidate {
            progman: 0x303A4,
            is_rs_desktop: true,
            visible: true,
            ex_noredir: false,
            child_defview: 0x40138,
            child_worker: 0x2020C,
            classic_worker: 0x999,
        };
        assert_eq!(
            pick_host_candidate(&[empty, rs_desktop]),
            Some(EmbedTarget { parent: 0x303A4 as HWND, insert_after: Some(0x40138 as HWND) }),
        );
        // rs-desktop without SHELLDLL_DefView falls back to child WorkerW.
        let rs_desktop_no_defview = HostCandidate { child_defview: 0, ..rs_desktop };
        assert_eq!(
            pick_host_candidate(&[empty, rs_desktop_no_defview]),
            Some(EmbedTarget { parent: 0x2020C as HWND, insert_after: None }),
        );

        // Win11 24H2+/26H2 Progman owning SHELLDLL_DefView (even with ex_noredir=false & stray utility WorkerW).
        let win11_raised_no_flag = HostCandidate {
            progman: 0x5000,
            is_rs_desktop: false,
            visible: true,
            ex_noredir: false,
            child_defview: 0x6000,
            child_worker: 0x6100,
            classic_worker: 0x7000,
        };
        assert_eq!(
            pick_host_candidate(&[empty, win11_raised_no_flag]),
            Some(EmbedTarget { parent: 0x5000 as HWND, insert_after: Some(0x6000 as HWND) }),
        );

        // Classic Win10/23H2 (SHELLDLL_DefView reparented onto sibling WorkerW).
        let win10_classic = HostCandidate {
            progman: 0x5000,
            is_rs_desktop: false,
            visible: true,
            ex_noredir: false,
            child_defview: 0,
            child_worker: 0,
            classic_worker: 0x7000,
        };
        assert_eq!(
            pick_host_candidate(&[empty, win10_classic]),
            Some(EmbedTarget { parent: 0x7000 as HWND, insert_after: None }),
        );

        assert_eq!(pick_host_candidate(&[empty]), None);
    }

    #[test]
    fn scene_surface_uses_layered_child_flag_while_video_stays_direct() {
        assert_ne!(surface_ex_style(true) & WS_EX_LAYERED, 0);
        assert_eq!(surface_ex_style(false) & WS_EX_LAYERED, 0);
        assert_ne!(surface_ex_style(true) & WS_EX_NOACTIVATE, 0);
        assert_ne!(surface_ex_style(false) & WS_EX_TOOLWINDOW, 0);
    }
}
