//! Screen recording engine: `Windows.Graphics.Capture` (isolated window or monitor),
//! zero-copy DXGI Desktop Duplication (6-surface D3D11 ring pool), high-resolution timer pacing
//! (30 / 60 / 120 / Monitor Hz), Media Foundation hardware HEVC / H.264 High L5.2,
//! per-application WASAPI process loopback audio isolation, optional microphone mixer,
//! Recorder Studio UI, and floating control HUD.

use super::*;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU32},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
    UI::HiDpi::SetThreadDpiAwarenessContext,
};

mod audio;
pub(crate) mod cfg;
mod gpu;
mod hud;
pub(crate) mod ipc;
mod mp4;
pub(crate) mod plan;
mod studio;
mod wgc;

use cfg::{AppAudioMode, CaptureMode, RecorderConfig};
use plan::Rt;

/// RAII guard pairing `CoInitializeEx` with `CoUninitialize` (only when init succeeded, never on `RPC_E_CHANGED_MODE`).
pub(super) struct ComGuard(bool);

impl ComGuard {
    pub(super) unsafe fn sta() -> Self {
        Self(windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok())
    }

    pub(super) unsafe fn mta() -> Self {
        Self(windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED).is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// A finished recording: its file, and why it ended when nobody stopped it.
pub(crate) type Film = (String, Option<String>);

/// How the last recording ended (taken by `rec_notice`).
pub(crate) static DONE: Mutex<Option<Result<Film, String>>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
static ACTIVE_STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static ACTIVE_LIVE: Mutex<Option<Arc<audio::LiveAudioControls>>> = Mutex::new(None);

/// True when running inside the main `topbar.exe` taskbar shell (not the isolated recorder host or standalone CLI).
fn use_isolated_host() -> bool {
    !ipc::is_host_process() && BAR.load(Relaxed) != 0
}

pub(crate) fn open_studio() {
    if use_isolated_host() {
        unsafe { ipc::spawn_or_focus_studio() };
    } else {
        studio::open_studio_local();
    }
}

pub(super) fn running_local() -> bool {
    RUNNING.load(Relaxed)
}

pub(crate) fn running() -> bool {
    RUNNING.load(Relaxed) || ipc::remote_running()
}

pub(super) fn stop_local() {
    if let Ok(g) = ACTIVE_STOP.lock() {
        if let Some(s) = g.as_ref() {
            s.store(true, Relaxed);
        }
    }
}

pub(crate) fn stop() {
    stop_local();
    if use_isolated_host() {
        unsafe { ipc::send_stop_to_host() };
    }
}

pub(super) fn toggle_mic_mute_local() {
    if let Ok(g) = ACTIVE_LIVE.lock() {
        if let Some(l) = g.as_ref() {
            let prev = l.mic_muted.load(Relaxed);
            l.mic_muted.store(!prev, Relaxed);
        }
    }
}

/// Toggles microphone mute during an active recording (e.g. `Ctrl+Shift+M`).
pub(crate) fn toggle_mic_mute() {
    if use_isolated_host() {
        unsafe { ipc::send_mic_mute_to_host() };
    } else {
        toggle_mic_mute_local();
    }
}

/// Wait briefly for an active recording to finalize when the bar exits.
pub(crate) fn finish() {
    stop();
    for _ in 0..80 {
        if !running() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Region recording entry point used by `clip.rs` (inherits FPS/quality/codec/mic from `RecorderConfig`).
pub(crate) fn start(r: Rt, sound_flag: bool) {
    if use_isolated_host() {
        if running() {
            return;
        }
        unsafe { ipc::spawn_region(r, sound_flag) };
    } else {
        start_local(r, sound_flag);
    }
}

pub(super) fn start_local(r: Rt, sound_flag: bool) {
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

/// Full Studio-configured recording entry point (supports isolated window, full monitor, or region).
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
    if ipc::is_host_process() {
        unsafe { ipc::notify_bar_state(true) };
    }
    let fps = cfg.fps.resolve(monitor_hz);
    thread::spawn(move || {
        let result = unsafe { session(cfg, target_hwnd, audio_pid, r, monitor_hmon, fps, stop_flag, live) };
        if let Ok(mut g) = ACTIVE_STOP.lock() {
            *g = None;
        }
        if let Ok(mut g) = ACTIVE_LIVE.lock() {
            *g = None;
        }
        if ipc::is_host_process() {
            unsafe {
                ipc::notify_bar_done(&result);
                ipc::notify_bar_state(false);
            }
            RUNNING.store(false, Relaxed);
            ipc::notify_host_idle();
        } else {
            if let Ok(mut d) = DONE.lock() {
                *d = Some(result);
            }
            RUNNING.store(false, Relaxed);
            let bar = BAR.load(Relaxed) as HWND;
            if !bar.is_null() {
                unsafe { PostMessageW(bar, SNIP, 7, 0) };
            }
        }
    });
}

fn new_file(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut t: SYSTEMTIME = unsafe { zeroed() };
    unsafe { GetLocalTime(&mut t) };
    let stem = shotcfg::file_name("Recording %Y-%m-%d %H-%M-%S", [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond], "");
    (1..).map(|n| dir.join(if n == 1 { format!("{stem}.mp4") } else { format!("{stem} ({n}).mp4") })).find(|p| !p.exists()).ok_or_else(String::new)
}

unsafe fn session(
    cfg: RecorderConfig,
    target_hwnd: Option<isize>,
    audio_pid: u32,
    r: Rt,
    monitor_hmon: isize,
    fps: u32,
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
    let fps_atom = Arc::new(AtomicU32::new(fps));
    let show_frame = cfg.mode == CaptureMode::Region;
    let (ring, pill) = hud::create_hud(
        r,
        show_frame,
        cfg.hide_hud_in_video,
        cfg.mic_enabled,
        cfg.click_highlight,
        stop_flag.clone(),
        paused.clone(),
        time_100ns.clone(),
        fps_atom,
        live.clone(),
    );
    if pill.is_null() {
        return Err("CreateWindowEx".into());
    }
    let (file, to) = (path.clone(), pill as isize);
    let stop_w = stop_flag.clone();
    let worker = thread::spawn(move || {
        let result = capture(&cfg, target_hwnd, audio_pid, r, monitor_hmon, fps, &file, &stop_w, &paused, &time_100ns, live);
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

// ---------- pointer & GDI fallback ----------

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
        bi.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size.0, biHeight: -size.1, biPlanes: 1, biBitCount: 32, ..zeroed() };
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

enum Source {
    Wgc(wgc::Wgc),
    Gpu(gpu::Gpu),
    Gdi(Screen),
}

impl Source {
    unsafe fn send(&mut self, out: &mp4::Mp4, pointer: &mut Pointer, show_cursor: bool, n: i64) -> windows::core::Result<()> {
        match self {
            Source::Wgc(w) => out.frame_on_gpu(&w.grab()?, n),
            Source::Gpu(g) => {
                let p = if show_cursor { pointer.now() } else { None };
                out.frame_on_gpu(&g.grab(p)?, n)
            }
            Source::Gdi(s) => out.frame(s.grab(show_cursor.then_some(pointer)), n),
        }
    }
}

/// High-resolution waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) for jitter-free 60/120/180 FPS pacing.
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

unsafe fn open_source<'a>(
    mf: &'a mp4::Mf,
    cfg: &RecorderConfig,
    target_hwnd: Option<isize>,
    r: Rt,
    monitor_hmon: isize,
    fps: u32,
    want_audio: bool,
    path: &Path,
) -> Result<(Source, mp4::Mp4<'a>), String> {
    let try_open_wgc = |target: wgc::WgcTarget| -> Option<(Source, mp4::Mp4<'a>)> {
        if !wgc::Wgc::supported() {
            return None;
        }
        let mut w = wgc::Wgc::open(mf, target, cfg.show_cursor, cfg.hide_yellow_border).ok()?;
        let (vw, vh) = w.size;
        let bps = plan::bitrate_for(vw, vh, fps, cfg.quality, cfg.codec);
        let out = mp4::Mp4::create(mf, path, vw, vh, fps, bps, cfg.codec, want_audio, Some(&w.manager)).ok()?;
        let tex = w.grab().ok()?;
        out.frame_on_gpu(&tex, 0).ok()?;
        Some((Source::Wgc(w), out))
    };

    if cfg.mode == CaptureMode::Window && let Some(hw) = target_hwnd {
        if let Some(opened) = try_open_wgc(wgc::WgcTarget::Window(hw)) {
            return Ok(opened);
        }
    }
    if cfg.mode == CaptureMode::Monitor && monitor_hmon != 0 {
        if let Some(opened) = try_open_wgc(wgc::WgcTarget::Monitor(monitor_hmon)) {
            return Ok(opened);
        }
    }

    let (vw, vh) = plan::video_size(r.2 - r.0, r.3 - r.1);
    let bps = plan::bitrate_for(vw, vh, fps, cfg.quality, cfg.codec);
    if let Some(mut g) = gpu::Gpu::open(mf, r, (vw, vh)) {
        if let Ok(out) = mp4::Mp4::create(mf, path, vw, vh, fps, bps, cfg.codec, want_audio, Some(&g.manager)) {
            let p = if cfg.show_cursor { Pointer::new(r).now() } else { None };
            if let Ok(tex) = g.grab(p) && out.frame_on_gpu(&tex, 0).is_ok() {
                return Ok((Source::Gpu(g), out));
            }
        }
    }

    let mut screen = Screen::new(r, (vw, vh)).ok_or("CreateDIBSection")?;
    let out = mp4::Mp4::create(mf, path, vw, vh, fps, bps, cfg::VideoCodec::H264, want_audio, None).map_err(|e| e.message())?;
    let mut ptr = Pointer::new(r);
    out.frame(screen.grab(cfg.show_cursor.then_some(&mut ptr)), 0).map_err(|e| e.message())?;
    Ok((Source::Gdi(screen), out))
}

unsafe fn capture(
    cfg: &RecorderConfig,
    target_hwnd: Option<isize>,
    audio_pid: u32,
    r: Rt,
    monitor_hmon: isize,
    fps: u32,
    path: &Path,
    until: &AtomicBool,
    paused: &AtomicBool,
    time_100ns: &AtomicI64,
    live: Arc<audio::LiveAudioControls>,
) -> Result<Option<String>, String> {
    SetThreadDpiAwarenessContext(-4isize as _);
    let _com = ComGuard::mta();
    SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    let Some(mf) = mp4::Mf::load() else {
        return Err(t!("В этой Windows нет Media Foundation: установите Media Feature Pack", "This Windows has no Media Foundation: install the Media Feature Pack", tr: "Bu Windows'ta Media Foundation bulunamadı: Media Feature Pack yükleyin", zh: "此 Windows 缺少 Media Foundation：请安装媒体功能包", tw: "此 Windows 缺少 Media Foundation：請安裝媒體功能套件", uk: "У цій Windows немає Media Foundation: установіть Media Feature Pack").into());
    };
    let mut audio_eng = audio::AudioEngine::open(cfg, audio_pid, path, live);
    let want_audio = audio_eng.wants_audio_stream();

    let result = open_source(&mf, cfg, target_hwnd, r, monitor_hmon, fps, want_audio, path).and_then(|(mut source, out)| {
        let recorded = record(&mut source, &mut audio_eng, &out, r, fps, cfg.show_cursor, until, paused, time_100ns);
        audio_eng.finish();
        let closed = out.finish();
        match (recorded, closed) {
            (Err(why), Err(_)) | (Ok(()), Err(why)) => Err(why.message()),
            (recorded, Ok(())) => Ok(recorded.err().map(|e| e.message())),
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

unsafe fn record(
    source: &mut Source,
    audio_eng: &mut audio::AudioEngine,
    out: &mp4::Mp4,
    r: Rt,
    fps: u32,
    show_cursor: bool,
    until: &AtomicBool,
    paused: &AtomicBool,
    time_100ns: &AtomicI64,
) -> windows::core::Result<()> {
    let mut pointer = Pointer::new(r);
    let timer = HiResTimer::new();
    let (begin, mut clock) = (Instant::now(), plan::Clock::default());
    let (mut last, mut written, mut pcm) = (0i64, 0i64, Vec::with_capacity(16384));
    let mut was_paused = false;
    let want_audio = audio_eng.wants_audio_stream();

    while !until.load(Relaxed) {
        let round = Instant::now();
        let real = ((round - begin).as_nanos() / 100) as i64;
        let p = paused.load(Relaxed);
        if p != was_paused {
            clock.set_paused(real, p);
            was_paused = p;
        }
        let now = clock.tick(real);
        time_100ns.store(now, Relaxed);

        if !p {
            let n = now * fps as i64 / 10_000_000;
            if n > last {
                source.send(out, &mut pointer, show_cursor, n)?;
                last = n;
            }
        }
        if want_audio {
            audio_eng.pump(p, &mut pcm);
            if !p {
                let hole = plan::silence(now, written + pcm.len() as i64 / 4);
                pcm.resize(pcm.len() + hole as usize * 4, 0);
                if !pcm.is_empty() {
                    out.sound(&pcm, written)?;
                    written += pcm.len() as i64 / 4;
                    pcm.clear();
                }
            }
        }
        let next_100ns = if p {
            250_000 // 25 ms idle poll while paused
        } else {
            ((last + 1) * 10_000_000 / fps as i64 + 1 - now).max(5_000)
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
    Ok(())
}

pub(crate) fn stop_text() -> &'static str {
    t!("Стоп", "Stop", ja: "停止", pt: "Parar", zh: "停止", cs: "Zastavit", es: "Detener", de: "Stopp", fr: "Arrêter", tr: "Durdur", tw: "停止", ko: "중지", uk: "Стоп")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies native 60/120 FPS hardware D3D11 + H.264 L5.2 / HEVC recording writes a playable MP4.
    /// Run manually on a GPU desktop: `cargo test -p topbar --bin topbar recorder_hw_60_120_verify -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn recorder_hw_60_120_verify() {
        unsafe {
            SetThreadDpiAwarenessContext(-4isize as _);
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            let mf = mp4::Mf::load().expect("Media Foundation");
            let (w, h) = (1920i32, 1080i32);
            let px = vec![0x40u8; (w * h * 4) as usize];
            for fps in [60u32, 120u32] {
                let path = std::env::temp_dir().join(format!("rustdows-verify-{fps}fps.mp4"));
                let g = gpu::Gpu::prepare(&mf, (0, 0, w, h), (w, h)).expect("D3D11 GPU");
                let bps = plan::bitrate_for(w, h, fps, cfg::QualityPreset::ScreenIdentical, cfg::VideoCodec::AutoHevc);
                let out = mp4::Mp4::create(&mf, &path, w, h, fps, bps, cfg::VideoCodec::AutoHevc, false, Some(&g.manager)).expect("MP4 create");
                let hevc = out.used_hevc;
                let tex = g.upload(&px).expect("upload");
                for n in 0..(fps as i64) {
                    out.frame_on_gpu(&tex, n).expect("frame_on_gpu");
                }
                out.finish().expect("finish");
                let film = mp4::play(&mf, &path, 5_000_000).expect("play");
                println!("verify {fps} FPS (hevc={hevc}, bps={} Mbps): {} frames, {:?}, end={} ms", bps / 1_000_000, film.frames, film.size, film.end / 10_000);
                let _ = std::fs::remove_file(&path);
                assert_eq!(film.size.0, w as usize);
                assert!((h as usize..=(h as usize).next_multiple_of(16)).contains(&film.size.1), "unexpected height {}", film.size.1);
                assert_eq!(film.frames, fps as usize);
            }
        }
    }
}
