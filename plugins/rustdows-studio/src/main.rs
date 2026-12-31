//! Standalone `Rustdows Studio` native-resolution screen recorder & per-app audio studio.
//! Pure Rust, hardware Media Foundation HEVC/H.264 VBR, zero NVIDIA bloat, Alt+Tab safe.
#![windows_subsystem = "windows"]
#![allow(unsafe_op_in_unsafe_fn)]

#[macro_use]
extern crate rustdows_common;

use std::{
    mem::zeroed,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Gdi::*,
        GdiPlus::{
            FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
            GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipFillPath,
            GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBrush,
            GpGraphics, GpPath, GpSolidFill, PixelOffsetModeHalf, SmoothingModeAntiAlias,
        },
    },
    System::{
        Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
        SystemInformation::GetLocalTime,
        Threading::{GetCurrentThread, OpenProcess, QueryFullProcessImageNameW, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL},
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext},
        Shell::ShellExecuteW,
        WindowsAndMessaging::*,
    },
};

mod audio;
mod cfg;
mod gpu;
mod hud;
mod ipc;
mod library;
mod mp4;
mod plan;
mod preview;
mod region;
mod studio;
mod wgc;
mod widgets;

use cfg::{AppAudioMode, CaptureMode, RecorderConfig};
use plan::Rt;

/// A finished recording: its file path, and why it ended early when nobody stopped it.
pub(crate) type Film = (String, Option<String>);

static RUNNING: AtomicBool = AtomicBool::new(false);
static ACTIVE_STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static ACTIVE_PAUSED: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static ACTIVE_TIME: Mutex<Option<Arc<AtomicI64>>> = Mutex::new(None);
static ACTIVE_FPS: Mutex<Option<Arc<AtomicU32>>> = Mutex::new(None);
static ACTIVE_LIVE: Mutex<Option<Arc<audio::LiveAudioControls>>> = Mutex::new(None);
static ACTIVE_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(crate) fn appdata_rustdows_file(name: &str) -> PathBuf {
    let base = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
    let primary = base.join("Rustdows").join(name);
    if primary.exists() {
        return primary;
    }
    let legacy = base.join(name);
    if legacy.exists() {
        return legacy;
    }
    primary
}

pub(crate) fn appdata_rustdows_write_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Rustdows").join(name)
}

pub(crate) unsafe fn exe_of(h: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, &mut pid);
    if pid == 0 {
        return String::new();
    }
    let p = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if p.is_null() {
        return String::new();
    }
    let (mut b, mut n) = ([0u16; 520], 520u32);
    let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
    CloseHandle(p);
    if ok == 0 { String::new() } else { String::from_utf16_lossy(&b[..n as usize]).to_lowercase() }
}

pub(crate) unsafe fn open_path(path: &Path) {
    let target = wide(&path.to_string_lossy());
    let verb = wide("open");
    ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
}

pub(crate) unsafe fn force_fg(hw: HWND) {
    if IsIconic(hw) != 0 {
        ShowWindow(hw, SW_RESTORE);
    }
    rustdows_common::fg::take_foreground(hw);
}

fn argb(colorref: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;
    (a << 24) | (r << 16) | (g << 8) | b
}

pub(crate) unsafe fn fill_round(dc: HDC, x: f32, y: f32, w: f32, h: f32, rad: f32, col: u32, alpha: f32) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let mut g: *mut GpGraphics = null_mut();
    let d = (rad * 2.0).min(w).min(h);
    if d <= 0.5 || GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
        let br = CreateSolidBrush(col);
        let rc = RECT {
            left: x.round() as i32,
            top: y.round() as i32,
            right: (x + w).round() as i32,
            bottom: (y + h).round() as i32,
        };
        FillRect(dc, &rc, br);
        DeleteObject(br);
        return;
    }
    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
    GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
    let mut path: *mut GpPath = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut path) == 0 && !path.is_null() {
        GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
        let mut br: *mut GpSolidFill = null_mut();
        if GdipCreateSolidFill(argb(col, alpha), &mut br) == 0 && !br.is_null() {
            GdipFillPath(g, br as *mut GpBrush, path);
            GdipDeleteBrush(br as *mut GpBrush);
        }
        GdipDeletePath(path);
    }
    GdipDeleteGraphics(g);
}

/// RAII guard pairing `CoInitializeEx` with `CoUninitialize` (only when init succeeded, never on `RPC_E_CHANGED_MODE`).
pub(crate) struct ComGuard(bool);

impl ComGuard {
    pub(crate) unsafe fn sta() -> Self {
        Self(CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok())
    }

    pub(crate) unsafe fn mta() -> Self {
        Self(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub(crate) fn running_local() -> bool {
    RUNNING.load(Relaxed)
}

pub(crate) fn running() -> bool {
    running_local()
}

pub(crate) fn stop_local() {
    if let Ok(g) = ACTIVE_STOP.lock() {
        if let Some(s) = g.as_ref() {
            s.store(true, Relaxed);
        }
    }
}

pub(crate) fn toggle_pause_local() {
    if let Ok(g) = ACTIVE_PAUSED.lock() {
        if let Some(p) = g.as_ref() {
            p.store(!p.load(Relaxed), Relaxed);
        }
    }
}

pub(crate) fn active_is_paused() -> bool {
    ACTIVE_PAUSED.lock().ok().and_then(|g| g.as_ref().map(|p| p.load(Relaxed))).unwrap_or(false)
}

pub(crate) fn active_elapsed_secs() -> u64 {
    ACTIVE_TIME
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|t| (t.load(Relaxed).max(0) / 10_000_000) as u64))
        .unwrap_or(0)
}

pub(crate) fn active_live_fps() -> u32 {
    ACTIVE_FPS.lock().ok().and_then(|g| g.as_ref().map(|f| f.load(Relaxed))).unwrap_or(0)
}

pub(crate) fn active_recording_path() -> Option<PathBuf> {
    ACTIVE_PATH.lock().ok().and_then(|g| g.clone())
}

pub(crate) fn toggle_app_mute_local() {
    if let Ok(g) = ACTIVE_LIVE.lock() {
        if let Some(l) = g.as_ref() {
            l.app_muted.store(!l.app_muted.load(Relaxed), Relaxed);
        }
    }
}

pub(crate) fn toggle_mic_mute_local() {
    if let Ok(g) = ACTIVE_LIVE.lock() {
        if let Some(l) = g.as_ref() {
            let prev = l.mic_muted.load(Relaxed);
            l.mic_muted.store(!prev, Relaxed);
        }
    }
}

pub(crate) fn stop_text() -> &'static str {
    t!("Стоп", "Stop", ja: "停止", pt: "Parar", zh: "停止", cs: "Zastavit", es: "Detener", de: "Stopp", fr: "Arrêter", tr: "Durdur", tw: "停止", ko: "중지", uk: "Стоп")
}

pub(crate) fn start_local(r: Rt, sound_flag: bool) {
    let mut c = RecorderConfig::load();
    c.mode = CaptureMode::Region;
    if !sound_flag {
        c.app_audio = AppAudioMode::Muted;
    } else if c.app_audio == AppAudioMode::Muted {
        c.app_audio = AppAudioMode::FullSystem;
    }
    let hz = unsafe { cfg::resolve_monitor_hz(c.monitor_idx) };
    start_configured(c, None, 0, r, 0, hz);
}

/// Starts a full Studio-configured recording (isolated window, full monitor, or region).
/// For `CaptureMode::Window`, `r` carries the window's host monitor rect so minimized/Alt-Tabbed
/// games always record at full native monitor resolution instead of 160x160.
pub(crate) fn start_configured(
    cfg: RecorderConfig,
    target_hwnd: Option<isize>,
    audio_pid: u32,
    r: Rt,
    monitor_hmon: isize,
    monitor_hz: u32,
) {
    if RUNNING.swap(true, Relaxed) {
        return;
    }
    let stop_flag = Arc::new(AtomicBool::new(false));
    let live = Arc::new(audio::LiveAudioControls::from_cfg(&cfg));
    if let Ok(mut g) = ACTIVE_STOP.lock() {
        *g = Some(stop_flag.clone());
    }
    if let Ok(mut g) = ACTIVE_LIVE.lock() {
        *g = Some(live.clone());
    }
    unsafe { ipc::notify_bar_state(true) };
    let bat = rustdows_common::power::battery_status();
    let (fps, unlimited, bps_scale, _) = cfg.effective_recording_params(monitor_hz, bat);
    let auto_copy = cfg.auto_copy_clipboard;
    thread::spawn(move || {
        let result = unsafe { session(cfg, target_hwnd, audio_pid, r, monitor_hmon, fps, bps_scale, unlimited, stop_flag, live) };
        if let Ok(ref film) = result && auto_copy {
            let copied = unsafe { library::copy_file_to_clipboard(null_mut(), Path::new(&film.0)) };
            studio::notify_clip_finished(copied);
        } else {
            studio::notify_clip_finished(false);
        }
        if let Ok(mut g) = ACTIVE_STOP.lock() {
            *g = None;
        }
        if let Ok(mut g) = ACTIVE_PAUSED.lock() {
            *g = None;
        }
        if let Ok(mut g) = ACTIVE_TIME.lock() {
            *g = None;
        }
        if let Ok(mut g) = ACTIVE_FPS.lock() {
            *g = None;
        }
        if let Ok(mut g) = ACTIVE_PATH.lock() {
            *g = None;
        }
        if let Ok(mut g) = ACTIVE_LIVE.lock() {
            *g = None;
        }
        unsafe {
            ipc::notify_bar_done(&result);
            ipc::notify_bar_state(false);
        }
        RUNNING.store(false, Relaxed);
        ipc::notify_host_idle();
    });
}

fn new_file(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut t: SYSTEMTIME = unsafe { zeroed() };
    unsafe { GetLocalTime(&mut t) };
    let stem = format!(
        "Recording {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    (1..)
        .map(|n| dir.join(if n == 1 { format!("{stem}.mp4") } else { format!("{stem} ({n}).mp4") }))
        .find(|p| !p.exists())
        .ok_or_else(String::new)
}

unsafe fn session(
    cfg: RecorderConfig,
    target_hwnd: Option<isize>,
    audio_pid: u32,
    r: Rt,
    monitor_hmon: isize,
    fps: u32,
    bps_scale: f64,
    unlimited: bool,
    stop_flag: Arc<AtomicBool>,
    live: Arc<audio::LiveAudioControls>,
) -> Result<Film, String> {
    SetThreadDpiAwarenessContext(-4isize as _);
    if cfg.countdown.seconds() > 0 {
        hud::run_countdown(r, cfg.countdown.seconds(), cfg.hide_hud_in_video, &stop_flag);
        if stop_flag.load(Relaxed) {
            return Err(String::from("Cancelled"));
        }
    }
    let path = new_file(&cfg.output_dir)?;
    let paused = Arc::new(AtomicBool::new(false));
    let time_100ns = Arc::new(AtomicI64::new(0));
    let fps_atom = Arc::new(AtomicU32::new(if unlimited { 0 } else { fps }));
    if let Ok(mut g) = ACTIVE_PAUSED.lock() {
        *g = Some(paused.clone());
    }
    if let Ok(mut g) = ACTIVE_TIME.lock() {
        *g = Some(time_100ns.clone());
    }
    if let Ok(mut g) = ACTIVE_FPS.lock() {
        *g = Some(fps_atom.clone());
    }
    if let Ok(mut g) = ACTIVE_PATH.lock() {
        *g = Some(path.clone());
    }
    let show_frame = cfg.mode == CaptureMode::Region;
    let (ring, pill) = hud::create_hud(
        r,
        show_frame,
        cfg.hide_hud_in_video,
        cfg.mic_enabled,
        cfg.click_highlight,
        unlimited,
        stop_flag.clone(),
        paused.clone(),
        time_100ns.clone(),
        fps_atom.clone(),
        live.clone(),
    );
    if pill.is_null() {
        return Err("CreateWindowEx".into());
    }
    let (file, to) = (path.clone(), pill as isize);
    let stop_w = stop_flag.clone();
    let worker = thread::spawn(move || {
        let result = capture(&cfg, target_hwnd, audio_pid, r, monitor_hmon, fps, bps_scale, unlimited, &file, &stop_w, &paused, &time_100ns, &fps_atom, live);
        PostMessageW(to as HWND, hud::OVER_MSG, 0, 0);
        result
    });
    let mut m: MSG = zeroed();
    while rustdows_common::msg::next(&mut m) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    stop_flag.store(true, Relaxed);
    if !ring.is_null() {
        DestroyWindow(ring);
    }
    let why = worker.join().unwrap_or_else(|_| Err(String::new()))?;
    Ok((path.to_string_lossy().into_owned(), why))
}

struct Pointer {
    r: Rt,
    known: (HCURSOR, i32, i32),
}

impl Pointer {
    fn new(r: Rt) -> Pointer {
        Pointer { r, known: (null_mut(), 0, 0) }
    }

    unsafe fn now(&mut self) -> Option<(windows::Win32::UI::WindowsAndMessaging::HCURSOR, i32, i32)> {
        let mut c: CURSORINFO = zeroed();
        c.cbSize = size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut c) == 0 || c.flags != CURSOR_SHOWING || c.hCursor.is_null() {
            return None;
        }
        if self.known.0 != c.hCursor {
            let mut i: ICONINFO = zeroed();
            if GetIconInfo(c.hCursor, &mut i) == 0 {
                return None;
            }
            DeleteObject(i.hbmMask);
            DeleteObject(i.hbmColor);
            self.known = (c.hCursor, i.xHotspot as i32, i.yHotspot as i32);
        }
        let (x, y) = (c.ptScreenPos.x - self.r.0 - self.known.1, c.ptScreenPos.y - self.r.1 - self.known.2);
        let near = x > -256 && y > -256 && x < self.r.2 - self.r.0 && y < self.r.3 - self.r.1;
        near.then_some((windows::Win32::UI::WindowsAndMessaging::HCURSOR(c.hCursor), x, y))
    }
}

struct Screen {
    r: Rt,
    size: (i32, i32),
    dc: HDC,
    old: HGDIOBJ,
    bmp: HBITMAP,
    bits: *mut u8,
}

impl Screen {
    unsafe fn new(r: Rt, size: (i32, i32)) -> Option<Screen> {
        let scr = GetDC(null_mut());
        let dc = CreateCompatibleDC(scr);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0,
            biHeight: -size.1,
            biPlanes: 1,
            biBitCount: 32,
            ..zeroed()
        };
        let mut bits = null_mut();
        let bmp = CreateDIBSection(scr, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        ReleaseDC(null_mut(), scr);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, bmp);
        SetStretchBltMode(dc, COLORONCOLOR as _);
        Some(Screen { r, size, dc, old, bmp, bits: bits.cast() })
    }

    unsafe fn grab(&mut self, pointer: Option<&mut Pointer>) -> &[u8] {
        let ((l, t, r, b), (w, h)) = (self.r, self.size);
        let scr = GetDC(null_mut());
        if w == (r - l) & !1 && h == (b - t) & !1 {
            BitBlt(self.dc, 0, 0, w, h, scr, l, t, SRCCOPY);
        } else {
            StretchBlt(self.dc, 0, 0, w, h, scr, l, t, r - l, b - t, SRCCOPY);
        }
        ReleaseDC(null_mut(), scr);
        if let Some(p) = pointer && let Some((cursor, x, y)) = p.now() {
            DrawIconEx(self.dc, x * w / (r - l), y * h / (b - t), cursor.0, 0, 0, 0, null_mut(), DI_NORMAL);
        }
        GdiFlush();
        std::slice::from_raw_parts(self.bits, w as usize * h as usize * 4)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

/// Maximum video textures allowed in-flight between capture and encoder threads.
/// Safely bounded inside the 16-slot D3D11 `RingPool` so capture never overwrites a texture NVENC is still reading.
const MAX_VIDEO_IN_FLIGHT: usize = 6;

enum EncoderMsg {
    VideoGpu { tex: mp4::SendCom<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>, n: i64 },
    VideoCpu { px: Vec<u8>, n: i64 },
    Audio { pcm: Vec<u8>, from: i64 },
}

/// Lock-free bounded video gate paired with an unbounded audio channel:
/// excess video frames drop in O(1) under temporary NVENC/NVMe backpressure without blocking
/// the capture/game loop or ever dropping WASAPI audio packets.
struct BoundedVideoSender<M> {
    tx: mpsc::Sender<M>,
    video_in_flight: Arc<AtomicUsize>,
    max_video_in_flight: usize,
    dropped_video: Arc<AtomicU64>,
}

impl<M> BoundedVideoSender<M> {
    fn new(max_video_in_flight: usize) -> (Self, mpsc::Receiver<M>, Arc<AtomicUsize>) {
        let (tx, rx) = mpsc::channel();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let sender = Self {
            tx,
            video_in_flight: in_flight.clone(),
            max_video_in_flight: max_video_in_flight.max(1),
            dropped_video: Arc::new(AtomicU64::new(0)),
        };
        (sender, rx, in_flight)
    }

    fn has_video_capacity(&self) -> bool {
        self.video_in_flight.load(Acquire) < self.max_video_in_flight
    }

    fn record_drop(&self) {
        self.dropped_video.fetch_add(1, Relaxed);
    }

    fn try_send_video(&self, msg: M) -> bool {
        let reserved = self
            .video_in_flight
            .try_update(AcqRel, Acquire, |cur| (cur < self.max_video_in_flight).then_some(cur + 1))
            .is_ok();
        if !reserved {
            self.dropped_video.fetch_add(1, Relaxed);
            return false;
        }
        if self.tx.send(msg).is_err() {
            self.video_in_flight.fetch_sub(1, Release);
            return false;
        }
        true
    }

    fn send_audio(&self, msg: M) -> bool {
        self.tx.send(msg).is_ok()
    }

    #[cfg(test)]
    fn dropped_count(&self) -> u64 {
        self.dropped_video.load(Relaxed)
    }
}

struct VideoSlotGuard<'a>(&'a AtomicUsize);

impl Drop for VideoSlotGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Release);
    }
}

struct EncoderHandle {
    sender: Option<BoundedVideoSender<EncoderMsg>>,
    failed: Arc<AtomicBool>,
    fps: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    used_hevc: bool,
    join: Option<thread::JoinHandle<Result<(), String>>>,
}

impl EncoderHandle {
    unsafe fn spawn(
        path: PathBuf,
        w: i32,
        h: i32,
        fps: u32,
        bps: u32,
        codec: cfg::VideoCodec,
        want_audio: bool,
        gpu_mgr: Option<mp4::SendCom<windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager>>,
        first_frame: EncoderMsg,
    ) -> Result<Self, String> {
        let (sender, rx, in_flight) = BoundedVideoSender::new(MAX_VIDEO_IN_FLIGHT);
        let failed = Arc::new(AtomicBool::new(false));
        let failed_w = failed.clone();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(u32, bool), String>>(1);

        let join = thread::Builder::new()
            .name("rustdows-encoder".into())
            .spawn(move || unsafe {
                let _com = ComGuard::mta();
                let Some(mf) = mp4::Mf::load() else {
                    let _ = init_tx.send(Err("Media Foundation load failed".into()));
                    return Ok(());
                };
                let out = match mp4::Mp4::create(&mf, &path, w, h, fps, bps, codec, want_audio, gpu_mgr.as_ref().map(|m| &m.0)) {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = init_tx.send(Err(e.message()));
                        return Ok(());
                    }
                };
                let first_res = match first_frame {
                    EncoderMsg::VideoGpu { tex, n } => out.frame_on_gpu(&tex.0, n),
                    EncoderMsg::VideoCpu { px, n } => out.frame(&px, n),
                    EncoderMsg::Audio { .. } => Ok(()),
                };
                if let Err(e) = first_res {
                    drop(out);
                    let _ = std::fs::remove_file(&path);
                    let _ = init_tx.send(Err(e.message()));
                    return Ok(());
                }
                let negotiated_fps = out.fps.max(1);
                let used_hevc = out.used_hevc;
                let _ = init_tx.send(Ok((negotiated_fps, used_hevc)));

                let mut last_video_n = 0i64;
                let mut write_err: Option<windows::core::Error> = None;

                while let Ok(msg) = rx.recv() {
                    match msg {
                        EncoderMsg::VideoGpu { tex, n } => {
                            let _slot = VideoSlotGuard(&in_flight);
                            if write_err.is_some() || n <= last_video_n {
                                continue;
                            }
                            // Encode each captured frame ONCE at its true presentation timestamp `n` (native MP4 VFR):
                            // never re-encode duplicate copies after a dropped frame so integrated / mid-range GPUs
                            // self-pace effortlessly under heavy game load without encoder queue snowballing.
                            if let Err(e) = out.frame_on_gpu(&tex.0, n) {
                                failed_w.store(true, Relaxed);
                                write_err = Some(e);
                                continue;
                            }
                            last_video_n = n;
                        }
                        EncoderMsg::VideoCpu { px, n } => {
                            let _slot = VideoSlotGuard(&in_flight);
                            if write_err.is_some() || n <= last_video_n {
                                continue;
                            }
                            if let Err(e) = out.frame(&px, n) {
                                failed_w.store(true, Relaxed);
                                write_err = Some(e);
                                continue;
                            }
                            last_video_n = n;
                        }
                        EncoderMsg::Audio { pcm, from } => {
                            if write_err.is_some() {
                                continue;
                            }
                            if let Err(e) = out.sound(&pcm, from) {
                                failed_w.store(true, Relaxed);
                                write_err = Some(e);
                            }
                        }
                    }
                }
                let fin = out.finish();
                match (write_err, fin) {
                    (Some(e), _) | (None, Err(e)) => Err(e.message()),
                    (None, Ok(())) => Ok(()),
                }
            })
            .map_err(|e| e.to_string())?;

        match init_rx.recv() {
            Ok(Ok((negotiated_fps, used_hevc))) => Ok(Self {
                sender: Some(sender),
                failed,
                fps: negotiated_fps,
                used_hevc,
                join: Some(join),
            }),
            Ok(Err(msg)) => {
                drop(sender);
                let _ = join.join();
                Err(msg)
            }
            Err(_) => {
                drop(sender);
                let _ = join.join();
                Err("Encoder thread exited during startup".into())
            }
        }
    }

    fn has_failed(&self) -> bool {
        self.failed.load(Relaxed)
    }

    fn has_video_capacity(&self) -> bool {
        self.sender.as_ref().is_some_and(|s| s.has_video_capacity())
    }

    fn record_drop(&self) {
        if let Some(s) = self.sender.as_ref() {
            s.record_drop();
        }
    }

    fn try_send_video(&self, msg: EncoderMsg) -> bool {
        self.sender.as_ref().is_some_and(|s| s.try_send_video(msg))
    }

    fn send_audio(&self, pcm: Vec<u8>, from: i64) -> bool {
        self.sender.as_ref().is_some_and(|s| s.send_audio(EncoderMsg::Audio { pcm, from }))
    }

    fn finish(mut self) -> Result<(), String> {
        self.sender.take();
        match self.join.take() {
            Some(j) => j.join().unwrap_or_else(|_| Err("Encoder thread panicked".into())),
            None => Ok(()),
        }
    }
}

impl Drop for EncoderHandle {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

enum Source {
    Wgc(wgc::Wgc),
    Gpu(gpu::Gpu),
    Gdi(Screen),
}

impl Source {
    unsafe fn grab_msg(&mut self, pointer: &mut Pointer, show_cursor: bool, n: i64) -> windows::core::Result<EncoderMsg> {
        match self {
            Source::Wgc(w) => Ok(EncoderMsg::VideoGpu { tex: mp4::SendCom(w.grab()?), n }),
            Source::Gpu(g) => {
                let p = if show_cursor { pointer.now() } else { None };
                Ok(EncoderMsg::VideoGpu { tex: mp4::SendCom(g.grab(p)?), n })
            }
            Source::Gdi(s) => Ok(EncoderMsg::VideoCpu {
                px: s.grab(show_cursor.then_some(pointer)).to_vec(),
                n,
            }),
        }
    }
}

struct HiResTimer(HANDLE);

impl HiResTimer {
    unsafe fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{CreateWaitableTimerExW, TIMER_ALL_ACCESS};
        const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x2;
        let h = CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
        (!h.is_null()).then_some(Self(h))
    }

    unsafe fn wait_100ns(&self, delta_100ns: i64) {
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject};
        if delta_100ns <= 0 {
            return;
        }
        let due = -delta_100ns;
        if SetWaitableTimer(self.0, &due, 0, None, null(), 0) != 0 {
            WaitForSingleObject(self.0, 250);
        }
    }
}

impl Drop for HiResTimer {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

unsafe fn open_source(
    mf: &mp4::Mf,
    cfg: &RecorderConfig,
    target_hwnd: Option<isize>,
    r: Rt,
    monitor_hmon: isize,
    fps: u32,
    bps_scale: f64,
    want_audio: bool,
    path: &Path,
) -> Result<(Source, EncoderHandle), String> {
    let scaled_bps = |vw: i32, vh: i32| -> u32 {
        let raw = plan::bitrate_for(vw, vh, fps, cfg.quality, cfg.codec);
        ((raw as f64 * bps_scale).round() as u32).max(4_000_000)
    };
    let try_open_wgc = |target: wgc::WgcTarget| -> Option<(Source, EncoderHandle)> {
        if !wgc::Wgc::supported() {
            return None;
        }
        let mut w = wgc::Wgc::open(mf, target, r, cfg.show_cursor, cfg.hide_yellow_border).ok()?;
        let (vw, vh) = w.size;
        let bps = scaled_bps(vw, vh);
        let tex = w.grab().ok()?;
        let enc = EncoderHandle::spawn(
            path.to_path_buf(),
            vw,
            vh,
            fps,
            bps,
            cfg.codec,
            want_audio,
            Some(mp4::SendCom(w.manager.clone())),
            EncoderMsg::VideoGpu { tex: mp4::SendCom(tex), n: 0 },
        )
        .ok()?;
        Some((Source::Wgc(w), enc))
    };

    let try_open_dxgi = || -> Option<(Source, EncoderHandle)> {
        let (vw, vh) = plan::video_size(r.2 - r.0, r.3 - r.1);
        let bps = scaled_bps(vw, vh);
        let mut g = gpu::Gpu::open(mf, r, (vw, vh))?;
        let p = if cfg.show_cursor { Pointer::new(r).now() } else { None };
        let tex = g.grab(p).ok()?;
        let enc = EncoderHandle::spawn(
            path.to_path_buf(),
            vw,
            vh,
            fps,
            bps,
            cfg.codec,
            want_audio,
            Some(mp4::SendCom(g.manager.clone())),
            EncoderMsg::VideoGpu { tex: mp4::SendCom(tex), n: 0 },
        )
        .ok()?;
        Some((Source::Gpu(g), enc))
    };

    match cfg.mode {
        CaptureMode::Window => {
            if let Some(hw) = target_hwnd
                && let Some(opened) = try_open_wgc(wgc::WgcTarget::Window(hw))
            {
                return Ok(opened);
            }
            if let Some(opened) = try_open_dxgi() {
                return Ok(opened);
            }
        }
        CaptureMode::Monitor => {
            // Prefer DXGI Desktop Duplication first on full monitor: direct scanout captures
            // Exclusive Fullscreen / Direct-Flip & stretched games with zero DWM overhead or yellow border.
            if let Some(opened) = try_open_dxgi() {
                return Ok(opened);
            }
            if monitor_hmon != 0
                && let Some(opened) = try_open_wgc(wgc::WgcTarget::Monitor(monitor_hmon))
            {
                return Ok(opened);
            }
        }
        CaptureMode::Region => {
            if let Some(opened) = try_open_dxgi() {
                return Ok(opened);
            }
        }
    }

    let (vw, vh) = plan::video_size(r.2 - r.0, r.3 - r.1);
    let bps = scaled_bps(vw, vh);
    let mut screen = Screen::new(r, (vw, vh)).ok_or("CreateDIBSection")?;
    let mut ptr = Pointer::new(r);
    let first = EncoderMsg::VideoCpu {
        px: screen.grab(cfg.show_cursor.then_some(&mut ptr)).to_vec(),
        n: 0,
    };
    let enc = EncoderHandle::spawn(path.to_path_buf(), vw, vh, fps, bps, cfg::VideoCodec::H264, want_audio, None, first)?;
    Ok((Source::Gdi(screen), enc))
}

#[allow(clippy::too_many_arguments)]
unsafe fn capture(
    cfg: &RecorderConfig,
    target_hwnd: Option<isize>,
    audio_pid: u32,
    r: Rt,
    monitor_hmon: isize,
    fps: u32,
    bps_scale: f64,
    unlimited: bool,
    path: &Path,
    until: &AtomicBool,
    paused: &AtomicBool,
    time_100ns: &AtomicI64,
    fps_atom: &AtomicU32,
    live: Arc<audio::LiveAudioControls>,
) -> Result<Option<String>, String> {
    SetThreadDpiAwarenessContext(-4isize as _);
    let _com = ComGuard::mta();
    SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    let Some(mf) = mp4::Mf::load() else {
        return Err(t!("В этой Windows нет Media Foundation: установите Media Feature Pack", "This Windows has no Media Foundation: install the Media Feature Pack", tr: "Bu Windows'ta Media Foundation bulunamadı: Media Feature Pack yükleyin", zh: "此 Windows 缺少 Media Foundation：请安装媒体功能包", tw: "此 Windows 缺少 Media Foundation：請安裝媒體功能套件", uk: "У цій Windows немає Media Foundation: установіть Media Feature Pack").into());
    };
    let want_audio = cfg.app_audio != AppAudioMode::Muted || cfg.mic_enabled;

    // Warm WASAPI streams BEFORE grabbing video frame 0 so frame 0 (pts=0) and audio sample 0 start together
    // without a 50–150 ms post-frame-0 activation gap.
    let mut audio_eng = audio::AudioEngine::open(cfg, audio_pid, path, live);
    let result = match open_source(&mf, cfg, target_hwnd, r, monitor_hmon, fps, bps_scale, want_audio, path) {
        Ok((mut source, encoder)) => {
            let recorded = record(
                &mut source,
                &mut audio_eng,
                &encoder,
                r,
                unlimited,
                cfg.show_cursor,
                cfg.battery_eco,
                until,
                paused,
                time_100ns,
                fps_atom,
            );
            audio_eng.finish();
            let closed = encoder.finish();
            match (recorded, closed) {
                (Err(why), Err(_)) => Err(why.message()),
                (Ok(_), Err(why)) => Err(why),
                (Ok(note), Ok(())) => Ok(note),
                (Err(why), Ok(())) => Ok(Some(why.message())),
            }
        }
        Err(e) => {
            audio_eng.finish();
            let _ = std::fs::remove_file(library::companion_mic_wav(path));
            Err(e)
        }
    };
    if result.is_err() {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(library::companion_mic_wav(path));
    }
    result
}

#[allow(clippy::too_many_arguments)]
unsafe fn record(
    source: &mut Source,
    audio_eng: &mut audio::AudioEngine,
    encoder: &EncoderHandle,
    r: Rt,
    unlimited: bool,
    show_cursor: bool,
    battery_guard: bool,
    until: &AtomicBool,
    paused: &AtomicBool,
    time_100ns: &AtomicI64,
    fps_atom: &AtomicU32,
) -> windows::core::Result<Option<String>> {
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    let mut pointer = Pointer::new(r);
    let timer = HiResTimer::new();
    // Drain WASAPI pre-roll buffered during D3D11/WGC/encoder startup so t=0 aligns with frame 0.
    audio_eng.flush_preroll();
    let fps = encoder.fps.max(1);
    let (begin, mut clock) = (Instant::now(), plan::Clock::default());
    let (mut last, mut written) = (0i64, 0i64);
    let mut fps_win_start = 0i64;
    let mut fps_win_frames = 0u32;
    let mut was_paused = false;
    let mut last_bat_check = 0i64;
    let mut early_note: Option<String> = None;
    let want_audio = audio_eng.wants_audio_stream();

    while !until.load(Relaxed) && !encoder.has_failed() {
        let round = Instant::now();
        let real = ((round - begin).as_nanos() / 100) as i64;
        let p = paused.load(Relaxed);
        if p != was_paused {
            clock.set_paused(real, p);
            was_paused = p;
        }
        let now = clock.tick(real);
        time_100ns.store(now, Relaxed);

        // Laptop critical-battery auto-save: finalize cleanly at <= 5% before sudden power loss corrupts the MP4.
        if battery_guard && real - last_bat_check >= 20_000_000 {
            last_bat_check = real;
            let bat = rustdows_common::power::battery_status();
            if bat.is_critical() {
                early_note = Some(
                    t!(
                        "Критический заряд батареи (≤5%): запись безопасно сохранена",
                        "Critical laptop battery (≤5%): recording safely saved",
                        tr: "Kritik pil seviyesi (≤%5): Kayıt bozulmaması için güvenle kaydedildi",
                        zh: "电池电量极低 (≤5%)：已安全保存录制文件",
                        tw: "電池電量極低 (≤5%)：已安全儲存錄影檔案",
                        uk: "Критичний заряд батареї (≤5%): запис безпечно збережено"
                    )
                    .into(),
                );
                break;
            }
        }

        if !p {
            let n = now * fps as i64 / 10_000_000;
            if n > last {
                if encoder.has_video_capacity() {
                    let msg = source.grab_msg(&mut pointer, show_cursor, n)?;
                    if encoder.try_send_video(msg) {
                        fps_win_frames = fps_win_frames.saturating_add(1);
                    }
                } else {
                    encoder.record_drop();
                }
                last = n;
                if unlimited {
                    let span = now - fps_win_start;
                    if span >= 5_000_000 {
                        let live_fps = ((fps_win_frames as i64 * 10_000_000) / span.max(1)).clamp(1, 2000) as u32;
                        fps_atom.store(live_fps, Relaxed);
                        fps_win_start = now;
                        fps_win_frames = 0;
                    }
                }
            }
        }
        if want_audio
            && !audio_eng.pump_to_clock(now, p, false, &mut written, |chunk, from| encoder.send_audio(chunk, from))
        {
            break;
        }
        let next_100ns = if p {
            250_000 // 25 ms idle poll while paused
        } else {
            ((last + 1) * 10_000_000 / fps as i64 + 1 - now).max(2_500)
        };
        let spent = (round.elapsed().as_nanos() / 100) as i64;
        let wait = next_100ns - spent;
        if wait > 0 {
            match &timer {
                Some(t) => t.wait_100ns(wait),
                None => thread::sleep(Duration::from_nanos(wait as u64 * 100)),
            }
        }
    }
    // Flush the remaining ~20 ms jitter cushion up to the exact end of the final video frame on Stop.
    if want_audio && !encoder.has_failed() {
        let final_video_end = ((last + 1) * 10_000_000 / fps as i64).max(time_100ns.load(Relaxed));
        let _ = audio_eng.pump_to_clock(final_video_end, false, true, &mut written, |chunk, from| encoder.send_audio(chunk, from));
    }
    Ok(early_note)
}

unsafe fn init_dpi_awareness() {
    if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
        SetProcessDPIAware();
    }
}

fn main() {
    unsafe {
        init_dpi_awareness();
        rustdows_common::style::load_private_fonts();
        let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, zeroed());
        inp.GdiplusVersion = 1;
        GdiplusStartup(&mut tok, &inp, null_mut());

        let argv: Vec<String> = std::env::args().collect();
        if let Some((r, sound)) = ipc::parse_region_args(&argv) {
            ipc::run_host(ipc::HostStart::Region(r, sound));
        } else {
            ipc::run_host(ipc::HostStart::Studio);
        }
        rustdows_common::vsync::stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_encoder_drops_excess_frames_without_blocking_capture() {
        let (tx, rx, in_flight) = BoundedVideoSender::<(bool, u64)>::new(MAX_VIDEO_IN_FLIGHT);
        // Simulate stalled encoder: send 20 video frames + 4 audio packets without draining rx.
        let mut accepted_video = 0usize;
        let t0 = Instant::now();
        for i in 0..20u64 {
            if tx.try_send_video((true, i)) {
                accepted_video += 1;
            }
            if i % 5 == 0 {
                assert!(tx.send_audio((false, i)), "audio packet must never be dropped");
            }
        }
        assert!(t0.elapsed() < Duration::from_millis(50), "capture thread must never block on stalled encoder");
        assert_eq!(accepted_video, MAX_VIDEO_IN_FLIGHT);
        assert_eq!(tx.dropped_count(), (20 - MAX_VIDEO_IN_FLIGHT) as u64);
        assert_eq!(in_flight.load(std::sync::atomic::Ordering::Acquire), MAX_VIDEO_IN_FLIGHT);

        // Drain the queued items on the consumer side and confirm audio was preserved intact.
        drop(tx);
        let mut got_video = 0usize;
        let mut got_audio = 0usize;
        while let Ok((is_video, _)) = rx.recv() {
            if is_video {
                got_video += 1;
                in_flight.fetch_sub(1, std::sync::atomic::Ordering::Release);
            } else {
                got_audio += 1;
            }
        }
        assert_eq!(got_video, MAX_VIDEO_IN_FLIGHT);
        assert_eq!(got_audio, 4);
        assert_eq!(in_flight.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    /// Uploads 4 shifted high-detail textured/checkerboard+gradient 1920x1080 frames (simulating moving game detail)
    /// for 60 frames @ 60 FPS and 120 frames @ 120 FPS, proving RTX/GPU hardware encoding produces
    /// full 1920x1080 resolution, high VBR bitrate, and low pixel error (near-lossless clarity).
    #[test]
    #[ignore]
    fn recorder_hw_60_120_high_entropy_verify() {
        unsafe {
            SetThreadDpiAwarenessContext(-4isize as _);
            let _com = ComGuard::mta();
            let mf = mp4::Mf::load().expect("Media Foundation");
            let (w, h) = (1920i32, 1080i32);
            let px_frames: Vec<Vec<u8>> = (0..4i32)
                .map(|k| {
                    let mut px = vec![0u8; (w * h * 4) as usize];
                    for y in 0..h {
                        for x in 0..w {
                            let sx = x + k * 19;
                            let sy = y + k * 11;
                            let i = ((y * w + x) * 4) as usize;
                            let checker = (((sx / 8) + (sy / 8)) & 1) as u8 * 90;
                            let fine = (((sx * 3 + sy * 5) ^ (sx * 7 - sy * 2)) & 0x3F) as u8;
                            let b = ((sx.rem_euclid(w) * 255 / w) as u8).saturating_add(fine / 2);
                            let g = ((sy.rem_euclid(h) * 255 / h) as u8).saturating_add(checker / 2);
                            let r = checker.saturating_add(fine);
                            px[i] = b;
                            px[i + 1] = g;
                            px[i + 2] = r;
                            px[i + 3] = 255;
                        }
                    }
                    px
                })
                .collect();
            for fps in [60u32, 120u32, cfg::FpsChoice::Unlimited.nominal_fps(180)] {
                let path = std::env::temp_dir().join(format!("rustdows-studio-quality-{fps}fps.mp4"));
                let _ = std::fs::remove_file(&path);
                let g = gpu::Gpu::prepare(&mf, (0, 0, w, h), (w, h)).expect("D3D11 GPU");
                let bps = plan::bitrate_for(w, h, fps, cfg::QualityPreset::ScreenIdentical, cfg::VideoCodec::AutoHevc);
                let textures: Vec<_> = px_frames.iter().map(|px| g.upload(px).expect("upload")).collect();
                let t_spawn = Instant::now();
                let enc = EncoderHandle::spawn(
                    path.clone(),
                    w,
                    h,
                    fps,
                    bps,
                    cfg::VideoCodec::AutoHevc,
                    true,
                    Some(mp4::SendCom(g.manager.clone())),
                    EncoderMsg::VideoGpu { tex: mp4::SendCom(textures[0].clone()), n: 0 },
                )
                .expect("async encoder spawn");
                let startup_ms = t_spawn.elapsed().as_secs_f64() * 1000.0;
                let hevc = enc.used_hevc;
                let total_frames = (fps as i64) * 2; // 2.0 s steady-state stream
                let t_steady = Instant::now();
                let mut audio_written = 0i64;
                let mut app_fifo = audio::SourceFifo::new();
                let mut mic_fifo = audio::SourceFifo::new();
                let mut gate_state = audio::GateState::default();
                let (mut ab, mut mb, mut sb) = (Vec::new(), Vec::new(), Vec::new());
                let mut app_phase = 0usize;
                let mut mic_phase = 0usize;
                let mut next_app_100ns = 0i64;
                let mut next_mic_100ns = 50_000i64; // 5 ms async hardware interrupt offset!
                for n in 1..total_frames {
                    while !enc.has_video_capacity() {
                        thread::sleep(Duration::from_micros(200));
                    }
                    assert!(enc.try_send_video(EncoderMsg::VideoGpu {
                        tex: mp4::SendCom(textures[(n as usize) % 4].clone()),
                        n,
                    }));
                    let now_100ns = n * 10_000_000 / fps as i64;
                    while next_app_100ns <= now_100ns {
                        let mut pkt = Vec::with_capacity(960);
                        for _ in 0..480 {
                            let s = 0.42 * (2.0 * std::f32::consts::PI * 440.0 * app_phase as f32 / 48_000.0).sin();
                            pkt.extend_from_slice(&[s, s]);
                            app_phase += 1;
                        }
                        app_fifo.push_stereo(&pkt);
                        next_app_100ns += 100_000;
                    }
                    while next_mic_100ns <= now_100ns {
                        let mut pkt = Vec::with_capacity(960);
                        for _ in 0..480 {
                            let s = 0.34 * (2.0 * std::f32::consts::PI * 700.0 * mic_phase as f32 / 48_000.0).sin();
                            pkt.extend_from_slice(&[s, s]);
                            mic_phase += 1;
                        }
                        mic_fifo.push_stereo(&pkt);
                        next_mic_100ns += 100_000;
                    }
                    assert!(audio::emit_clocked_blocks(
                        &mut app_fifo,
                        &mut mic_fifo,
                        true,
                        true,
                        now_100ns,
                        false,
                        1.0,
                        1.0,
                        false,
                        cfg::NoiseGate::Off,
                        &mut gate_state,
                        &mut ab,
                        &mut mb,
                        &mut sb,
                        None,
                        None,
                        &mut audio_written,
                        &mut |pcm, from| enc.send_audio(pcm, from),
                    ));
                }
                // Feed final 10 ms up to t = 2.000s and flush remaining cushion!
                while next_app_100ns <= 20_000_000 {
                    let mut pkt = Vec::with_capacity(960);
                    for _ in 0..480 {
                        let s = 0.42 * (2.0 * std::f32::consts::PI * 440.0 * app_phase as f32 / 48_000.0).sin();
                        pkt.extend_from_slice(&[s, s]);
                        app_phase += 1;
                    }
                    app_fifo.push_stereo(&pkt);
                    next_app_100ns += 100_000;
                }
                while next_mic_100ns <= 20_000_000 {
                    let mut pkt = Vec::with_capacity(960);
                    for _ in 0..480 {
                        let s = 0.34 * (2.0 * std::f32::consts::PI * 700.0 * mic_phase as f32 / 48_000.0).sin();
                        pkt.extend_from_slice(&[s, s]);
                        mic_phase += 1;
                    }
                    mic_fifo.push_stereo(&pkt);
                    next_mic_100ns += 100_000;
                }
                assert!(audio::emit_clocked_blocks(
                    &mut app_fifo,
                    &mut mic_fifo,
                    true,
                    true,
                    20_000_000,
                    true,
                    1.0,
                    1.0,
                    false,
                    cfg::NoiseGate::Off,
                    &mut gate_state,
                    &mut ab,
                    &mut mb,
                    &mut sb,
                    None,
                    None,
                    &mut audio_written,
                    &mut |pcm, from| enc.send_audio(pcm, from),
                ));
                let t_fin = Instant::now();
                enc.finish().expect("async encoder finish");
                let steady_ms = t_steady.elapsed().as_secs_f64() * 1000.0;
                let fin_ms = t_fin.elapsed().as_secs_f64() * 1000.0;
                let avg_frame_ms = steady_ms / (total_frames - 1) as f64;
                let file_bytes = std::fs::metadata(&path).expect("metadata").len();
                let actual_bps = file_bytes * 4; // 2.0 s clip -> * 8 / 2
                let film = mp4::play(&mf, &path, 0).expect("play");
                let vid_dur = (film.end as f64 / 10_000_000.0) + (1.0 / fps as f64);
                let aud_dur = film.sound as f64 / plan::HZ as f64;
                let av_diff = (vid_dur - aud_dur).abs();
                // Count silent 10 ms chop transitions across steady-state decoded AAC audio (skip AAC priming first/last 40 ms).
                let total_10ms = film.pcm.len() / 960;
                let mut chop_transitions = 0usize;
                let mut silent_10ms = 0usize;
                let mut prev_loud = None::<bool>;
                for w_idx in 4..total_10ms.saturating_sub(4) {
                    let peak = film.pcm[w_idx * 960..(w_idx + 1) * 960]
                        .iter()
                        .map(|&v| (v as i32).abs())
                        .max()
                        .unwrap_or(0);
                    let loud = peak > 4_000;
                    if !loud {
                        silent_10ms += 1;
                    }
                    if let Some(pl) = prev_loud && pl != loud {
                        chop_transitions += 1;
                    }
                    prev_loud = Some(loud);
                }
                let mut sum_err = 0u64;
                let mut count = 0u64;
                for y in (0..h as usize).step_by(4) {
                    for x in (0..w as usize).step_by(4) {
                        let i = (y * w as usize + x) * 4;
                        for ch in 0..3 {
                            sum_err += (film.px[i + ch] as i32 - px_frames[0][i + ch] as i32).unsigned_abs() as u64;
                            count += 1;
                        }
                    }
                }
                let mae = sum_err as f64 / count as f64;
                println!(
                    "QUALITY {fps} FPS (hevc={hevc}) ASYNC+DUAL-AUDIO: size={:?}, frames={}, target={} Mbps, actual={:.1} Mbps, startup={startup_ms:.0}ms, steady={avg_frame_ms:.2}ms/f (fin={fin_ms:.0}ms), vid={vid_dur:.3}s, aud={aud_dur:.3}s, |d|={av_diff:.3}s, silent10ms={silent_10ms}, chops={chop_transitions}, MAE={mae:.2}/255",
                    film.size,
                    film.frames,
                    bps / 1_000_000,
                    actual_bps as f64 / 1_000_000.0
                );
                let _ = std::fs::remove_file(&path);
                assert_eq!(film.size.0, w as usize);
                assert!(film.size.1 >= h as usize, "height shrunk to {}", film.size.1);
                assert_eq!(film.frames, total_frames as usize);
                assert!(avg_frame_ms < 4.5, "real-time NVENC too slow at {fps} FPS: {avg_frame_ms:.2} ms/frame");
                assert!(av_diff < 0.06, "A/V duration desync too large: {av_diff:.3}s (vid={vid_dur:.3}s, aud={aud_dur:.3}s)");
                assert_eq!(silent_10ms, 0, "decoded AAC audio had {silent_10ms} silent 10ms chop holes!");
                assert_eq!(chop_transitions, 0, "decoded AAC audio had {chop_transitions} chop transitions!");
                assert!(actual_bps >= 12_000_000, "actual bitrate too low: {:.1} Mbps", actual_bps as f64 / 1_000_000.0);
                assert!(mae < 6.0, "pixel error too high: {mae:.2}/255");
            }
        }
    }
}
