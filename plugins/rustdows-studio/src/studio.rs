//! Dedicated Apple/Oxid Liquid Glass `Rustdows Studio` (`v1.0.0`, `920 × 640`).
//! - 3 Tabs (`Stüdyo`, `Kliplerim`, `Gelişmiş`) with uncapped `rustdows_common::vsync` spring animations
//! - Live `16:9` scene preview (`4 Hz`, `0.0%` CPU when parked or recording)
//! - True Unlimited FPS (uncapped VFR) + 30 / 60 / 120 FPS modes & Smart Laptop Battery Eco guard
//! - Proportional HiDPI laptop auto-fit scaling (`effective_layout_dpi`) & precision touchpad smooth wheel
//! - Calibrated `-48..0 dB` Peak-Hold VU meters, mute toggles, wheel ±5% & right-click 100% reset
//! - Built-in Recordings Library with fast MF frame thumbnails, inline rename, Recycle Bin & Discord `CF_HDROP` copy
//! - Borrow-free 2-phase modal dispatch (`v0.9.1` crash-proof invariant preserved)

use super::{
    audio::{self, AppTarget, LiveAudioControls},
    cfg::{
        AppAudioMode, CaptureMode, Countdown, FpsChoice, MonitorInfo, NoiseGate, QualityPreset,
        RecorderConfig, StudioPreset, VideoCodec, list_monitors,
    },
    library::{self, ClipEntry, ClipMetaState, THUMB_H, THUMB_READY_MSG, THUMB_W, ThumbCache},
    plan,
    preview::{IconCache, PREV_H, PREV_W, PREVIEW_READY_MSG, PreviewTarget, PreviewWorker, aspect_fit_rect},
    widgets::{self, PeakHoldState},
};
use rustdows_common::{
    audio::{Dev as AudioDev, devices as audio_devices},
    power::{self as sys_power, BatteryStatus},
    spring::{Spring, SpringParams},
    style::{icon_face, pal, rgb, ui_face},
    vsync,
};
use std::{
    cell::{Cell, RefCell},
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext},
        Input::KeyboardAndMouse::{
            ReleaseCapture, SetCapture, VK_BACK, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_RETURN, VK_SPACE,
        },
        WindowsAndMessaging::*,
    },
};

const W_LOGICAL: i32 = 920;
const H_LOGICAL: i32 = 640;
const VU_TIMER: usize = 1;
const VU_TIMER_MS: u32 = 66;
const STUDIO_VSYNC_SLOT: u8 = 3;
const STUDIO_CLIP_DONE_MSG: u32 = WM_APP + 12;
const WM_DPICHANGED_MSG: u32 = 0x02E0;
const LIB_VISIBLE_CARDS: usize = 4;

static OPEN: AtomicBool = AtomicBool::new(false);
static STUDIO_HW: AtomicIsize = AtomicIsize::new(0);
static START_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn now_ms() -> u64 {
    START_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub(crate) fn notify_clip_finished(auto_copied: bool) {
    let hw = STUDIO_HW.load(Relaxed) as HWND;
    if !hw.is_null() && unsafe { IsWindow(hw) } != 0 {
        unsafe { PostMessageW(hw, STUDIO_CLIP_DONE_MSG, usize::from(auto_copied), 0) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StudioTab {
    Capture,
    Library,
    Settings,
}

impl StudioTab {
    fn index(self) -> usize {
        match self {
            Self::Capture => 0,
            Self::Library => 1,
            Self::Settings => 2,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Tab(StudioTab),
    PresetBtn,
    Minimize,
    Close,
    // Tab 1: Capture
    Mode(CaptureMode),
    WinPick,
    WinRefresh,
    MonPick,
    Fps(FpsChoice),
    Quality(QualityPreset),
    Codec(VideoCodec),
    AppAudio(AppAudioMode),
    AudioAppPick,
    OutputDevPick,
    AppMuteToggle,
    AppVolSlide,
    MicToggle,
    MicPick,
    MicMuteToggle,
    MicVolSlide,
    NoiseGate(NoiseGate),
    SeparateWav,
    Cursor,
    ClickRing,
    HideBorder,
    HideHud,
    // Tab 2: Library
    LibRefresh,
    ClipPlay(usize),
    ClipCopy(usize),
    ClipReveal(usize),
    ClipRename(usize),
    ClipDelete(usize),
    // Tab 3: Settings & Laptop Power
    AutoCopy,
    KeepStudio,
    BatteryEcoToggle,
    Countdown(Countdown),
    DirPick,
    DirOpen,
    // Bottom transport
    PauseResume,
    StartStop,
}

struct StudioResources {
    dpi: i32,
    f_title: HFONT,
    f_sec: HFONT,
    f_txt: HFONT,
    f_sm: HFONT,
    f_xs: HFONT,
    f_ico: HFONT,
    f_ico_lg: HFONT,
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
            f_title: font(dpi, 15, 700),
            f_sec: font(dpi, 12, 650),
            f_txt: font(dpi, 12, 500),
            f_sm: font(dpi, 11, 450),
            f_xs: font(dpi, 9, 600),
            f_ico: ico(dpi, 13),
            f_ico_lg: ico(dpi, 18),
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
            for f in [self.f_title, self.f_sec, self.f_txt, self.f_sm, self.f_xs, self.f_ico, self.f_ico_lg] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
}

struct StudioSprings {
    tab: Spring,
    mode: Spring,
    fps: Spring,
    qual: Spring,
    audio: Spring,
    mic: Spring,
    wav: Spring,
    cur: Spring,
    ring: Spring,
    bdr: Spring,
    hud: Spring,
    auto_copy: Spring,
    keep_studio: Spring,
    battery_eco: Spring,
    last_us: u64,
}

impl StudioSprings {
    fn from_cfg(cfg: &RecorderConfig) -> Self {
        let b = |v: bool| Spring::new(if v { 1.0 } else { 0.0 });
        Self {
            tab: Spring::new(0.0),
            mode: Spring::new(mode_idx(cfg.mode) as f32),
            fps: Spring::new(fps_idx(cfg.fps) as f32),
            qual: Spring::new(qual_idx(cfg.quality) as f32),
            audio: Spring::new(audio_idx(cfg.app_audio) as f32),
            mic: b(cfg.mic_enabled),
            wav: b(cfg.separate_mic_wav),
            cur: b(cfg.show_cursor),
            ring: b(cfg.click_highlight),
            bdr: b(cfg.hide_yellow_border),
            hud: b(cfg.hide_hud_in_video),
            auto_copy: b(cfg.auto_copy_clipboard),
            keep_studio: b(cfg.keep_studio_on_record),
            battery_eco: b(cfg.battery_eco),
            last_us: 0,
        }
    }

    fn sync_targets(&mut self, tab: StudioTab, cfg: &RecorderConfig) {
        self.tab.set_target(tab.index() as f32);
        self.mode.set_target(mode_idx(cfg.mode) as f32);
        self.fps.set_target(fps_idx(cfg.fps) as f32);
        self.qual.set_target(qual_idx(cfg.quality) as f32);
        self.audio.set_target(audio_idx(cfg.app_audio) as f32);
        self.mic.set_target(if cfg.mic_enabled { 1.0 } else { 0.0 });
        self.wav.set_target(if cfg.separate_mic_wav { 1.0 } else { 0.0 });
        self.cur.set_target(if cfg.show_cursor { 1.0 } else { 0.0 });
        self.ring.set_target(if cfg.click_highlight { 1.0 } else { 0.0 });
        self.bdr.set_target(if cfg.hide_yellow_border { 1.0 } else { 0.0 });
        self.hud.set_target(if cfg.hide_hud_in_video { 1.0 } else { 0.0 });
        self.auto_copy.set_target(if cfg.auto_copy_clipboard { 1.0 } else { 0.0 });
        self.keep_studio.set_target(if cfg.keep_studio_on_record { 1.0 } else { 0.0 });
        self.battery_eco.set_target(if cfg.battery_eco { 1.0 } else { 0.0 });
    }

    fn step_all(&mut self, dt: f32) -> bool {
        let p = SpringParams::SNAPPY;
        let b = SpringParams::BOUNCY;
        let mut moving = false;
        for s in [&mut self.tab, &mut self.mode, &mut self.fps, &mut self.qual, &mut self.audio] {
            moving |= s.step(dt, p);
        }
        for s in [
            &mut self.mic,
            &mut self.wav,
            &mut self.cur,
            &mut self.ring,
            &mut self.bdr,
            &mut self.hud,
            &mut self.auto_copy,
            &mut self.keep_studio,
            &mut self.battery_eco,
        ] {
            moving |= s.step(dt, b);
        }
        moving
    }
}

fn mode_idx(m: CaptureMode) -> usize {
    match m {
        CaptureMode::Monitor => 0,
        CaptureMode::Window => 1,
        CaptureMode::Region => 2,
    }
}

fn fps_idx(f: FpsChoice) -> usize {
    match f {
        FpsChoice::Fps30 => 0,
        FpsChoice::Fps60 => 1,
        FpsChoice::Fps120 => 2,
        FpsChoice::Unlimited => 3,
    }
}

fn qual_idx(q: QualityPreset) -> usize {
    match q {
        QualityPreset::ScreenIdentical => 0,
        QualityPreset::High => 1,
        QualityPreset::Balanced => 2,
    }
}

fn audio_idx(a: AppAudioMode) -> usize {
    match a {
        AppAudioMode::TargetAppOnly => 0,
        AppAudioMode::FullSystem => 1,
        AppAudioMode::Muted => 2,
    }
}

enum StudioAction {
    None,
    Minimize,
    Close,
    SetCapture(u8),
    SetAffinity(bool),
    PickPreset { rc: RECT },
    PickWindow { rc: RECT, names: Vec<String>, current: usize },
    PickMonitor { rc: RECT, names: Vec<String>, current: usize },
    PickAudioApp { rc: RECT, names: Vec<String>, current: usize },
    PickOutputDev { rc: RECT, names: Vec<String>, current: usize },
    PickMic { rc: RECT, names: Vec<String>, current: usize },
    PickDir { current: PathBuf },
    OpenDir { path: PathBuf },
    PlayClip { path: PathBuf },
    CopyClip { path: PathBuf },
    RevealClip { path: PathBuf },
    RecycleClip { path: PathBuf },
    StartRegion { cfg: RecorderConfig, audio_pid: u32, keep_studio: bool },
    StartRecording {
        cfg: RecorderConfig,
        target_hwnd: Option<isize>,
        audio_pid: u32,
        rect: plan::Rt,
        hmon: isize,
        hz: u32,
        keep_studio: bool,
    },
    StopRecording,
    PauseResume,
}

enum PickerResult {
    Preset(StudioPreset),
    Window(usize),
    Monitor(usize),
    AudioApp(usize),
    OutputDev(usize),
    Mic(usize),
    Dir(PathBuf),
}

struct ToastState {
    text: String,
    ok: bool,
    until_ms: u64,
}

struct StudioState {
    hwnd: isize,
    dpi: i32,
    tab: StudioTab,
    cfg: RecorderConfig,
    monitors: Vec<MonitorInfo>,
    windows: Vec<AppTarget>,
    outputs: Vec<AudioDev>,
    mics: Vec<AudioDev>,
    selected_win: usize,
    selected_audio_app: usize,
    live: Arc<LiveAudioControls>,
    probe_stop: Arc<AtomicBool>,
    probe_done: Arc<AtomicBool>,
    clips: Vec<ClipEntry>,
    scroll_idx: usize,
    editing_clip: Option<usize>,
    rename_buf: String,
    disk_cache: Option<(u64, u64)>,
    disk_last_ms: u64,
    bat: BatteryStatus,
    bat_last_ms: u64,
    wheel_accum: i32,
    toast: Option<ToastState>,
    app_hold: PeakHoldState,
    mic_hold: PeakHoldState,
    springs: StudioSprings,
    hits: Vec<(RECT, Hit)>,
    hover: Option<Hit>,
    drag: u8, // 0 none, 1 app vol, 2 mic vol
    last_vu: (u32, u32, bool, bool, u64),
    res: Option<StudioResources>,
    icons: IconCache,
    preview: PreviewWorker,
    thumbs: ThumbCache,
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

fn vu_changed(last: &mut (u32, u32, bool, bool, u64), cur: (u32, u32, bool, bool, u64)) -> bool {
    if *last == cur {
        false
    } else {
        *last = cur;
        true
    }
}

fn set_toast(s: &mut StudioState, text: impl Into<String>, ok: bool) {
    s.toast = Some(ToastState { text: text.into(), ok, until_ms: now_ms().saturating_add(3600) });
}

fn trigger_anim(hw: HWND, s: &mut StudioState) {
    s.springs.sync_targets(s.tab, &s.cfg);
    if !hw.is_null() {
        vsync::request(hw, STUDIO_VSYNC_SLOT);
    }
}

fn refresh_library(s: &mut StudioState) {
    let active = super::active_recording_path();
    s.clips = library::scan_recordings_dir(&s.cfg.output_dir, active.as_deref());
    for c in &mut s.clips {
        c.meta = s.thumbs.get_or_request(&c.path, c.size_bytes, c.is_active_recording);
    }
    let max_scroll = s.clips.len().saturating_sub(LIB_VISIBLE_CARDS);
    if s.scroll_idx > max_scroll {
        s.scroll_idx = max_scroll;
    }
    if let Some(ei) = s.editing_clip && ei >= s.clips.len() {
        s.editing_clip = None;
        s.rename_buf.clear();
    }
    s.disk_last_ms = 0;
}

fn studio_is_minimized(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(hwnd as HWND) != 0 && IsIconic(hwnd as HWND) != 0 }
}

fn sync_preview_target(s: &StudioState) {
    let active = s.hwnd != 0 && !studio_is_minimized(s.hwnd) && s.tab == StudioTab::Capture && !super::running();
    let (mon_rect, hwnd) = if s.cfg.mode == CaptureMode::Window {
        if let Some(w) = s.windows.get(s.selected_win) {
            let hm = unsafe { MonitorFromWindow(w.hwnd as HWND, MONITOR_DEFAULTTONEAREST) } as isize;
            let mr = s.monitors.iter().find(|m| m.hmon == hm).or_else(|| s.monitors.first()).map_or((0, 0, 1920, 1080), |m| m.rect);
            (mr, w.hwnd)
        } else {
            let mr = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map_or((0, 0, 1920, 1080), |m| m.rect);
            (mr, 0)
        }
    } else {
        let mr = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map_or((0, 0, 1920, 1080), |m| m.rect);
        (mr, 0)
    };
    s.preview.update_target(PreviewTarget {
        active,
        mode: s.cfg.mode,
        hwnd,
        mon_rect,
        notify_hwnd: s.hwnd,
    });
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

/// Computes an effective layout DPI so the full `920 × 640` Studio canvas scales proportionally
/// inside compact or high-DPI laptop work areas (`1366×768 @ 125%`, `1920×1080 @ 150%/175%`)
/// without ever clipping the bottom Start Recording bar (`y = 576..640`).
fn effective_layout_dpi(monitor_dpi: i32, work_w: i32, work_h: i32) -> i32 {
    let base_dpi = monitor_dpi.max(96);
    let pad = (16 * base_dpi) / 96;
    let avail_w = (work_w - pad).max(560);
    let avail_h = (work_h - pad).max(420);
    let fit_w_dpi = avail_w * 96 / W_LOGICAL;
    let fit_h_dpi = avail_h * 96 / H_LOGICAL;
    base_dpi.min(fit_w_dpi).min(fit_h_dpi).max(60)
}

/// Accumulates precision touchpad micro-deltas (`±15`..`±30`) into standard `WHEEL_DELTA` (`120`) steps,
/// resetting immediately when scroll direction reverses.
fn accumulate_wheel_steps(accum: &mut i32, delta: i32) -> i32 {
    if delta == 0 {
        return 0;
    }
    if (*accum > 0 && delta < 0) || (*accum < 0 && delta > 0) {
        *accum = 0;
    }
    *accum += delta;
    let steps = *accum / 120;
    *accum %= 120;
    steps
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
    let my_gen = s.live.begin_probe();
    if super::running() || studio_is_minimized(s.hwnd) {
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
    let out_id = s.cfg.output_device_id.clone();
    let mic_on = s.cfg.mic_enabled;
    let mic_id = s.cfg.mic_device_id.clone();
    thread::spawn(move || {
        unsafe { audio::probe_vu_tick(app_mode, target_pid, &out_id, mic_on, &mic_id, &live, &stop, my_gen) };
        done.store(true, Relaxed);
    });
}

fn stop_probe_and_wait() {
    let done = try_with_st_mut(|s| {
        s.probe_stop.store(true, Relaxed);
        let _ = s.live.begin_probe();
        s.preview.update_target(PreviewTarget::default());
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
    if s.selected_audio_app > 0 {
        s.windows.get(s.selected_audio_app - 1).map_or(0, |w| w.pid)
    } else if s.cfg.mode == CaptureMode::Window {
        s.windows.get(s.selected_win).map_or(0, |w| w.pid)
    } else {
        // In Full Monitor / Region mode with "Auto" (0), 0 falls back cleanly to Full System audio
        // instead of silently isolating whatever random background/IDE window sat first in Z-order.
        0
    }
}

fn current_canvas_and_bps(s: &StudioState) -> (i32, i32, FpsChoice, u32, u32, bool) {
    let mon = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first());
    let mon_hz = mon.map_or(60, |m| m.hz);
    let (nom_fps, _is_unlim, bps_scale, eco_active) = s.cfg.effective_recording_params(mon_hz, s.bat);
    let eff_fps = if eco_active && matches!(s.cfg.fps, FpsChoice::Fps120 | FpsChoice::Unlimited) {
        FpsChoice::Fps60
    } else {
        s.cfg.fps
    };
    let (rw, rh) = if s.cfg.mode == CaptureMode::Window && let Some(w) = s.windows.get(s.selected_win) {
        let mut wr: RECT = unsafe { zeroed() };
        let got = unsafe { GetWindowRect(w.hwnd as HWND, &mut wr) };
        let hm = unsafe { MonitorFromWindow(w.hwnd as HWND, MONITOR_DEFAULTTONEAREST) } as isize;
        let m = s.monitors.iter().find(|m| m.hmon == hm).or(mon);
        let mon_sz = m.map_or((1920, 1080), |m| (m.rect.2 - m.rect.0, m.rect.3 - m.rect.1));
        let item_sz = if got != 0 { (wr.right - wr.left, wr.bottom - wr.top) } else { (0, 0) };
        let zoomed = unsafe { IsZoomed(w.hwnd as HWND) } != 0;
        plan::resolve_window_canvas(item_sz, mon_sz, w.is_iconic, zoomed)
    } else {
        mon.map_or((1920, 1080), |m| (m.rect.2 - m.rect.0, m.rect.3 - m.rect.1))
    };
    let raw_bps = plan::bitrate_for(rw, rh, nom_fps, s.cfg.quality, s.cfg.codec);
    let bps = ((raw_bps as f64 * bps_scale).round() as u32).max(4_000_000);
    (rw, rh, eff_fps, nom_fps, bps, eco_active)
}

fn fps_display_text(choice: FpsChoice) -> &'static str {
    match choice {
        FpsChoice::Fps30 => "30 FPS",
        FpsChoice::Fps60 => "60 FPS",
        FpsChoice::Fps120 => "120 FPS",
        FpsChoice::Unlimited => t!("Без лимита", "Unlimited FPS", tr: "Sınırsız FPS", tw: "無限制 FPS"),
    }
}

fn codec_short_text(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::AutoHevc => "HEVC",
        VideoCodec::H264 => "H.264",
    }
}

fn refresh_disk_cache(s: &mut StudioState, bps: u32) {
    let t = now_ms();
    if s.disk_cache.is_none() || t.saturating_sub(s.disk_last_ms) > 4000 {
        s.disk_cache = library::disk_capacity_estimate(&s.cfg.output_dir, bps);
        s.disk_last_ms = t;
    }
}

unsafe fn run_studio() {
    SetThreadDpiAwarenessContext(-4isize as _);
    let _com = crate::ComGuard::sta();
    let cfg = RecorderConfig::load();
    let monitors = list_monitors();
    let windows = audio::list_audio_target_apps();
    let outputs = audio_devices(false);
    let mics = audio_devices(true);
    let live = Arc::new(LiveAudioControls::from_cfg(&cfg));
    let springs = StudioSprings::from_cfg(&cfg);

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(mon, &mut mi);
    let (mut raw_dpi, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut raw_dpi, &mut dy);
    let work_w = mi.rcWork.right - mi.rcWork.left;
    let work_h = mi.rcWork.bottom - mi.rcWork.top;
    let dpi = effective_layout_dpi(raw_dpi.max(96) as i32, work_w, work_h);

    let initial_win = windows.iter().position(|w| w.is_fullscreen_like).unwrap_or(0);
    let mut st = StudioState {
        hwnd: 0,
        dpi,
        tab: StudioTab::Capture,
        cfg,
        monitors,
        windows,
        outputs,
        mics,
        selected_win: initial_win,
        selected_audio_app: 0,
        live,
        probe_stop: Arc::new(AtomicBool::new(false)),
        probe_done: Arc::new(AtomicBool::new(true)),
        clips: Vec::new(),
        scroll_idx: 0,
        editing_clip: None,
        rename_buf: String::new(),
        disk_cache: None,
        disk_last_ms: 0,
        bat: sys_power::battery_status(),
        bat_last_ms: now_ms(),
        wheel_accum: 0,
        toast: None,
        app_hold: PeakHoldState::default(),
        mic_hold: PeakHoldState::default(),
        springs,
        hits: Vec::new(),
        hover: None,
        drag: 0,
        last_vu: (u32::MAX, u32::MAX, false, false, 0),
        res: None,
        icons: IconCache::new(),
        preview: PreviewWorker::new(),
        thumbs: ThumbCache::new(0),
    };
    refresh_library(&mut st);
    restart_probe(&mut st);
    ST.set(Some(st));

    let hi = GetModuleHandleW(null());
    let cls = crate::wide("RustdowsRecStudio");
    let h_ico_big = LoadImageW(hi, std::ptr::without_provenance::<u16>(1), IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED) as HICON;
    let h_ico_sm = LoadImageW(hi, std::ptr::without_provenance::<u16>(1), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED) as HICON;
    let mut wc: WNDCLASSEXW = zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.style = CS_DBLCLKS;
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(studio_proc);
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.hIcon = h_ico_big;
    wc.hIconSm = if h_ico_sm.is_null() { h_ico_big } else { h_ico_sm };
    wc.lpszClassName = cls.as_ptr();
    RegisterClassExW(&wc);

    let w = px(W_LOGICAL, dpi);
    let h = px(H_LOGICAL, dpi);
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
    try_with_st_mut(|s| {
        s.hwnd = hw as isize;
        s.thumbs.set_hwnd(hw as isize);
        sync_preview_target(s);
    });
    if !h_ico_big.is_null() {
        SendMessageW(hw, WM_SETICON, ICON_BIG as usize, h_ico_big as isize);
    }
    if !h_ico_sm.is_null() {
        SendMessageW(hw, WM_SETICON, ICON_SMALL as usize, h_ico_sm as isize);
    }
    let dark: i32 = 1;
    let round: i32 = 2;
    let border: u32 = rgb(72, 76, 94);
    DwmSetWindowAttribute(hw, 20, &dark as *const _ as *const _, 4);
    DwmSetWindowAttribute(hw, 33, &round as *const _ as *const _, 4);
    DwmSetWindowAttribute(hw, 34, &border as *const _ as *const _, 4);
    if try_with_st(|st| st.cfg.hide_hud_in_video).unwrap_or(false) && super::running() {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE);
    }
    crate::force_fg(hw);
    SetTimer(hw, VU_TIMER, VU_TIMER_MS, None);

    let mut m: MSG = zeroed();
    while rustdows_common::msg::next(&mut m) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    vsync::cancel(STUDIO_VSYNC_SLOT);
    if let Some(s) = ST.take() {
        s.probe_stop.store(true, Relaxed);
        let _ = s.live.begin_probe();
    }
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
        let (dc, f_title, f_sec, f_txt, f_sm, f_xs, f_ico, f_ico_lg) = (
            r.mem_dc, r.f_title, r.f_sec, r.f_txt, r.f_sm, r.f_xs, r.f_ico, r.f_ico_lg,
        );

        let bg = CreateSolidBrush(rgb(16, 17, 22));
        FillRect(dc, &c, bg);
        DeleteObject(bg);
        SetBkMode(dc, TRANSPARENT as i32);

        let accent = pal().accent;
        let rec_on = super::running();
        let rec_paused = rec_on && super::active_is_paused();
        let t_ms = now_ms();
        let (rw, rh, eff_fps, nom_fps, est_bps, eco_active) = current_canvas_and_bps(s);
        refresh_disk_cache(s, est_bps);
        let free_str = s.disk_cache.map(|(b, _)| library::format_bytes(b)).unwrap_or_else(|| "—".into());
        let est_str = s.disk_cache.map(|(_, sc)| library::format_duration_remaining(sc)).unwrap_or_else(|| "—".into());
        let mb_per_min = ((est_bps as f64 / 8.0) * 60.0 / (1024.0 * 1024.0)).round() as u32;

        let mut hits = Vec::with_capacity(64);
        let hov = s.hover;
        let push = |hits: &mut Vec<(RECT, Hit)>, rc: RECT, h: Hit| {
            hits.push((rc, h));
            (rc, hov == Some(h))
        };

        // ── Header Bar ────────────────────────────────────────────────────────
        let hbg = CreateSolidBrush(rgb(20, 21, 28));
        FillRect(dc, &RECT { left: 0, top: 0, right: cw, bottom: px(62, dpi) }, hbg);
        DeleteObject(hbg);
        let hline = CreateSolidBrush(rgb(58, 62, 78));
        FillRect(dc, &RECT { left: 0, top: px(62, dpi), right: cw, bottom: px(63, dpi) }, hline);
        DeleteObject(hline);

        let dot_col = if rec_on {
            if rec_paused { rgb(255, 159, 10) } else { rgb(255, 69, 58) }
        } else {
            rgb(48, 209, 88)
        };
        let d = px(10, dpi) as f32;
        crate::fill_round(dc, px(20, dpi) as f32, px(20, dpi) as f32, d, d, d * 0.5, dot_col, 1.0);
        SelectObject(dc, f_title);
        SetTextColor(dc, rgb(246, 247, 252));
        DrawTextW(dc, crate::wide("Rustdows Studio").as_ptr(), -1, &mut r_dpi(38, 12, 198, 36, dpi), DT_SINGLELINE | DT_VCENTER);
        crate::fill_round(dc, px(198, dpi) as f32, px(17, dpi) as f32, px(46, dpi) as f32, px(17, dpi) as f32, px(6, dpi) as f32, rgb(42, 46, 62), 1.0);
        SelectObject(dc, f_xs);
        SetTextColor(dc, rgb(145, 202, 255));
        DrawTextW(dc, crate::wide("v1.0.0").as_ptr(), -1, &mut r_dpi(198, 17, 244, 34, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);

        SelectObject(dc, f_xs);
        SetTextColor(dc, rgb(140, 146, 164));
        DrawTextW(
            dc,
            crate::wide(t!("Чистый Rust · Без лимита FPS · Без NVIDIA", "Pure Rust · Unlimited FPS · Zero NVIDIA", tr: "Saf Rust · Sınırsız FPS · Sıfır NVIDIA", tw: "純 Rust · 無限制 FPS · 免 NVIDIA")).as_ptr(),
            -1,
            &mut r_dpi(38, 37, 252, 54, dpi),
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );

        let clips_tab = if s.clips.is_empty() {
            t!("Клипы", "Clips", tr: "Kliplerim", tw: "片段").to_string()
        } else {
            format!("{} ({})", t!("Клипы", "Clips", tr: "Kliplerim", tw: "片段"), s.clips.len())
        };
        let tab_items = [
            t!("Студия", "Studio", tr: "Stüdyo", tw: "錄製室"),
            clips_tab.as_str(),
            t!("Ещё", "Advanced", tr: "Gelişmiş", tw: "進階"),
        ];
        let tab_hov = [StudioTab::Capture, StudioTab::Library, StudioTab::Settings].iter().position(|t| hov == Some(Hit::Tab(*t)));
        let (tab_rc, preset_rc) = if s.bat.has_battery {
            (r_dpi(254, 14, 582, 48, dpi), r_dpi(678, 16, 808, 46, dpi))
        } else {
            (r_dpi(274, 14, 646, 48, dpi), r_dpi(664, 16, 800, 46, dpi))
        };
        let tab_rects = widgets::draw_segmented(dc, tab_rc, &tab_items, s.springs.tab.value, tab_hov, dpi, f_txt, accent);
        for (i, tr) in tab_rects.into_iter().enumerate() {
            let tab_id = match i {
                0 => StudioTab::Capture,
                1 => StudioTab::Library,
                _ => StudioTab::Settings,
            };
            hits.push((tr, Hit::Tab(tab_id)));
        }

        if s.bat.has_battery {
            let (bat_r, bat_h) = push(&mut hits, r_dpi(590, 16, 672, 46, dpi), Hit::BatteryEcoToggle);
            widgets::draw_battery_pill(dc, bat_r, s.bat, s.cfg.battery_eco, bat_h, dpi, f_xs);
        }

        let (pr_r, pr_h) = push(&mut hits, preset_rc, Hit::PresetBtn);
        widgets::draw_action_pill(
            dc,
            pr_r,
            t!("⚡ Профиль ▾", "⚡ Preset ▾", tr: "⚡ Hızlı Profil ▾", tw: "⚡ 預設檔 ▾"),
            rgb(38, 42, 56),
            rgb(92, 102, 134),
            rgb(230, 236, 252),
            px(8, dpi),
            f_sm,
            pr_h,
        );
        let (min_r, min_h) = push(&mut hits, r_dpi(816, 16, 852, 46, dpi), Hit::Minimize);
        widgets::draw_action_pill(dc, min_r, "\u{E921}", rgb(32, 34, 42), rgb(72, 76, 94), rgb(224, 228, 240), px(8, dpi), f_ico, min_h);
        let (cls_r, cls_h) = push(&mut hits, r_dpi(860, 16, 896, 46, dpi), Hit::Close);
        widgets::draw_action_pill(
            dc,
            cls_r,
            "\u{E8BB}",
            if cls_h { rgb(210, 52, 48) } else { rgb(32, 34, 42) },
            rgb(72, 76, 94),
            rgb(245, 245, 250),
            px(8, dpi),
            f_ico,
            false,
        );

        // ── Tab Body ──────────────────────────────────────────────────────────
        match s.tab {
            StudioTab::Capture => {
                // LEFT COLUMN
                // Card 1: Live 16:9 Stage Preview
                widgets::draw_glass_card(dc, r_dpi(18, 74, 452, 326, dpi), dpi);
                let stage = r_dpi(30, 86, 440, 314, dpi);
                widgets::fill_round_bordered(
                    dc,
                    stage.left as f32,
                    stage.top as f32,
                    (stage.right - stage.left) as f32,
                    (stage.bottom - stage.top) as f32,
                    px(9, dpi) as f32,
                    rgb(8, 9, 12),
                    1.0,
                    rgb(64, 68, 84),
                    0.5,
                    1.0,
                );
                let inner_stage = RECT {
                    left: stage.left + px(2, dpi),
                    top: stage.top + px(2, dpi),
                    right: stage.right - px(2, dpi),
                    bottom: stage.bottom - px(2, dpi),
                };
                let pframe = s.preview.latest();
                let window_iconic = s.cfg.mode == CaptureMode::Window && s.windows.get(s.selected_win).is_some_and(|w| w.is_iconic);
                let mut shield = window_iconic;
                if let Some(pf) = pframe.as_ref() {
                    shield |= pf.alt_tab_shield;
                    let fit = aspect_fit_rect(inner_stage, pf.src_w, pf.src_h);
                    widgets::blit_bgra_rect(dc, fit, &pf.bgra, PREV_W, PREV_H);
                } else if !shield {
                    SelectObject(dc, f_ico_lg);
                    SetTextColor(dc, rgb(76, 82, 102));
                    let mut ir = inner_stage;
                    DrawTextW(dc, crate::wide("\u{E7F4}").as_ptr(), -1, &mut ir, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(120, 126, 144));
                    let mut lr = RECT { left: inner_stage.left, top: inner_stage.top + px(42, dpi), right: inner_stage.right, bottom: inner_stage.bottom };
                    DrawTextW(dc, crate::wide(t!("Ожидание кадра…", "Live preview ready…", tr: "Canlı önizleme hazırlanıyor…", tw: "即時預覽準備中…")).as_ptr(), -1, &mut lr, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                }
                if shield {
                    let badge = r_dpi(54, 178, 416, 218, dpi);
                    widgets::fill_round_bordered(
                        dc,
                        badge.left as f32,
                        badge.top as f32,
                        (badge.right - badge.left) as f32,
                        (badge.bottom - badge.top) as f32,
                        px(10, dpi) as f32,
                        rgb(16, 18, 24),
                        0.88,
                        rgb(255, 159, 10),
                        0.85,
                        1.2,
                    );
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(255, 200, 96));
                    let mut bt = badge;
                    let msg = format!("🛡 Alt+Tab {} · {rw}×{rh}", t!("защита активна", "shield active", tr: "Koruması Aktif", tw: "保護已啟用"));
                    DrawTextW(dc, crate::wide(&msg).as_ptr(), -1, &mut bt, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
                }
                // Top-left live pill
                let live_bg = if rec_on { rgb(188, 40, 38) } else { rgb(18, 20, 26) };
                let live_lbl = if rec_on {
                    format!("● {} {}", t!("ЗАПИСЬ", "REC", tr: "KAYITTA", tw: "錄製中"), plan::time_text(super::active_elapsed_secs()))
                } else {
                    t!("● ПРЕВЬЮ", "● LIVE PREVIEW", tr: "● CANLI ÖNİZLEME", tw: "● 即時預覽").into()
                };
                widgets::fill_round_bordered(dc, px(40, dpi) as f32, px(96, dpi) as f32, px(138, dpi) as f32, px(22, dpi) as f32, px(11, dpi) as f32, live_bg, 0.88, rgb(255, 255, 255), 0.16, 1.0);
                SelectObject(dc, f_xs);
                SetTextColor(dc, if rec_on { rgb(255, 255, 255) } else { rgb(108, 232, 144) });
                DrawTextW(dc, crate::wide(&live_lbl).as_ptr(), -1, &mut r_dpi(40, 96, 178, 118, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);

                // Bottom-left spec pill
                let spec_txt = if eco_active {
                    format!("{rw}×{rh} · 🔋 {} · {}", fps_display_text(eff_fps), codec_short_text(s.cfg.codec))
                } else {
                    format!("{rw}×{rh} · {} · {}", fps_display_text(eff_fps), codec_short_text(s.cfg.codec))
                };
                crate::fill_round(dc, px(40, dpi) as f32, px(284, dpi) as f32, px(258, dpi) as f32, px(22, dpi) as f32, px(7, dpi) as f32, rgb(14, 15, 20), 0.88);
                SelectObject(dc, f_xs);
                SetTextColor(dc, if eco_active { rgb(142, 238, 174) } else { rgb(232, 236, 248) });
                DrawTextW(dc, crate::wide(&spec_txt).as_ptr(), -1, &mut r_dpi(48, 284, 292, 306, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);

                // Bottom-right bitrate pill
                let br_txt = format!("~{} Mbps VBR", est_bps / 1_000_000);
                crate::fill_round(dc, px(316, dpi) as f32, px(284, dpi) as f32, px(114, dpi) as f32, px(22, dpi) as f32, px(7, dpi) as f32, rgb(14, 15, 20), 0.86);
                SetTextColor(dc, rgb(135, 198, 255));
                DrawTextW(dc, crate::wide(&br_txt).as_ptr(), -1, &mut r_dpi(316, 284, 430, 306, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);

                // Card 2: Capture Source
                widgets::draw_glass_card(dc, r_dpi(18, 336, 452, 430, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Источник записи", "Capture source", tr: "Kayıt Kaynağı", tw: "擷取來源")).as_ptr(), -1, &mut r_dpi(32, 343, 300, 361, dpi), DT_SINGLELINE | DT_VCENTER);

                let m_items = [
                    t!("Весь экран", "Full monitor", tr: "Tam Ekran", tw: "整個螢幕"),
                    t!("Окно", "App window", tr: "Uygulama", tw: "應用程式"),
                    t!("Область", "Region", tr: "Özel Bölge", tw: "自訂區域"),
                ];
                let m_modes = [CaptureMode::Monitor, CaptureMode::Window, CaptureMode::Region];
                let m_hov = m_modes.iter().position(|m| hov == Some(Hit::Mode(*m)));
                let m_rects = widgets::draw_segmented(dc, r_dpi(32, 364, 438, 392, dpi), &m_items, s.springs.mode.value, m_hov, dpi, f_sm, accent);
                for (i, rc) in m_rects.into_iter().enumerate() {
                    hits.push((rc, Hit::Mode(m_modes[i])));
                }
                match s.cfg.mode {
                    CaptureMode::Monitor => {
                        let lbl = s.monitors.get(s.cfg.monitor_idx).or_else(|| s.monitors.first()).map(|m| m.label.as_str()).unwrap_or("Monitor 1");
                        let (rc, h) = push(&mut hits, r_dpi(32, 398, 400, 424, dpi), Hit::MonPick);
                        widgets::draw_icon_dropdown(dc, rc, None, "\u{E7F4}", lbl, None, h, dpi, f_sm, f_xs, f_ico);
                        let (rr, rh) = push(&mut hits, r_dpi(406, 398, 438, 424, dpi), Hit::WinRefresh);
                        widgets::draw_action_pill(dc, rr, "\u{E72C}", rgb(36, 37, 46), rgb(74, 78, 96), rgb(224, 228, 240), px(8, dpi), f_ico, rh);
                    }
                    CaptureMode::Window => {
                        let (lbl, icon, badge) = if let Some(w) = s.windows.get(s.selected_win) {
                            let ic = s.icons.get_for_window(w.hwnd, &w.exe);
                            (format!("{}  ({})", w.title, w.exe), ic, w.is_iconic.then_some("Alt-Tab"))
                        } else {
                            (t!("Нет открытых окон", "No open windows", tr: "Açık pencere yok", tw: "沒有開啟的視窗").into(), None, None)
                        };
                        let (rc, h) = push(&mut hits, r_dpi(32, 398, 400, 424, dpi), Hit::WinPick);
                        widgets::draw_icon_dropdown(dc, rc, icon, "\u{E737}", &lbl, badge, h, dpi, f_sm, f_xs, f_ico);
                        let (rr, rh) = push(&mut hits, r_dpi(406, 398, 438, 424, dpi), Hit::WinRefresh);
                        widgets::draw_action_pill(dc, rr, "\u{E72C}", rgb(36, 37, 46), rgb(74, 78, 96), rgb(224, 228, 240), px(8, dpi), f_ico, rh);
                    }
                    CaptureMode::Region => {
                        SelectObject(dc, f_sm);
                        SetTextColor(dc, rgb(162, 168, 186));
                        DrawTextW(dc, crate::wide(t!("Нажмите «Начать», чтобы выбрать область экрана.", "Click Start Recording to draw a capture region.", tr: "Kaydı Başlat'a basınca ekrandan bölge seçeceksin.", tw: "點擊開始錄製後拖曳選取螢幕區域。")).as_ptr(), -1, &mut r_dpi(34, 398, 436, 424, dpi), DT_SINGLELINE | DT_VCENTER);
                    }
                }

                // Card 3: Video & Unlimited FPS
                widgets::draw_glass_card(dc, r_dpi(18, 440, 452, 566, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Видео и FPS", "Video & FPS", tr: "Görüntü & FPS", tw: "視訊與 FPS")).as_ptr(), -1, &mut r_dpi(32, 447, 220, 465, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(135, 198, 255));
                let mbm = format!("~{mb_per_min} {} · BT.709", t!("МБ/мин", "MB/min", tr: "MB/dk", tw: "MB/分"));
                DrawTextW(dc, crate::wide(&mbm).as_ptr(), -1, &mut r_dpi(220, 447, 438, 465, dpi), DT_SINGLELINE | DT_RIGHT | DT_VCENTER);

                let f_items = [
                    "30 FPS",
                    "60 FPS",
                    "120 FPS",
                    t!("Без лимита", "Unlimited", tr: "Sınırsız", tw: "無限制"),
                ];
                let f_choices = [FpsChoice::Fps30, FpsChoice::Fps60, FpsChoice::Fps120, FpsChoice::Unlimited];
                let f_hov = f_choices.iter().position(|f| hov == Some(Hit::Fps(*f)));
                let f_rects = widgets::draw_segmented(dc, r_dpi(32, 469, 438, 497, dpi), &f_items, s.springs.fps.value, f_hov, dpi, f_sm, accent);
                for (i, rc) in f_rects.into_iter().enumerate() {
                    hits.push((rc, Hit::Fps(f_choices[i])));
                }

                let q_items = [
                    t!("Как на экране", "Screen-identical", tr: "Ekranla Birebir", tw: "與螢幕相同"),
                    t!("Высокое", "High", tr: "Yüksek", tw: "高"),
                    t!("Баланс", "Balanced", tr: "Dengeli", tw: "平衡"),
                ];
                let q_choices = [QualityPreset::ScreenIdentical, QualityPreset::High, QualityPreset::Balanced];
                let q_hov = q_choices.iter().position(|q| hov == Some(Hit::Quality(*q)));
                let q_rects = widgets::draw_segmented(dc, r_dpi(32, 503, 438, 529, dpi), &q_items, s.springs.qual.value, q_hov, dpi, f_sm, accent);
                for (i, rc) in q_rects.into_iter().enumerate() {
                    hits.push((rc, Hit::Quality(q_choices[i])));
                }

                let (c1, c1h) = push(&mut hits, r_dpi(32, 535, 231, 557, dpi), Hit::Codec(VideoCodec::AutoHevc));
                let on_hevc = s.cfg.codec == VideoCodec::AutoHevc;
                widgets::draw_action_pill(
                    dc,
                    c1,
                    t!("HEVC (Аппаратный)", "HEVC (Hardware)", tr: "HEVC (Donanım)", tw: "HEVC（硬體）"),
                    if on_hevc { rgb(52, 82, 148) } else { rgb(34, 36, 44) },
                    if on_hevc { rgb(104, 152, 240) } else { rgb(66, 70, 86) },
                    if on_hevc { rgb(255, 255, 255) } else { rgb(176, 182, 198) },
                    px(6, dpi),
                    f_xs,
                    c1h,
                );
                let (c2, c2h) = push(&mut hits, r_dpi(239, 535, 438, 557, dpi), Hit::Codec(VideoCodec::H264));
                let on_h264 = s.cfg.codec == VideoCodec::H264;
                widgets::draw_action_pill(
                    dc,
                    c2,
                    "H.264 High Level 5.2",
                    if on_h264 { rgb(52, 82, 148) } else { rgb(34, 36, 44) },
                    if on_h264 { rgb(104, 152, 240) } else { rgb(66, 70, 86) },
                    if on_h264 { rgb(255, 255, 255) } else { rgb(176, 182, 198) },
                    px(6, dpi),
                    f_xs,
                    c2h,
                );

                // RIGHT COLUMN
                // Card 4: App/Game Audio Mixer
                widgets::draw_glass_card(dc, r_dpi(466, 74, 902, 220, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Звук программы / игры", "App / Game Audio", tr: "Program / Oyun Sesi", tw: "程式 / 遊戲音訊")).as_ptr(), -1, &mut r_dpi(480, 82, 748, 100, dpi), DT_SINGLELINE | DT_VCENTER);
                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(120, 128, 148));
                DrawTextW(dc, crate::wide("WASAPI Loopback").as_ptr(), -1, &mut r_dpi(748, 82, 888, 100, dpi), DT_SINGLELINE | DT_RIGHT | DT_VCENTER);

                let a_items = [
                    t!("Эта программа", "Target app", tr: "Seçili Program", tw: "目標程式"),
                    t!("Вся система", "Full system", tr: "Tüm Sistem", tw: "系統音訊"),
                    t!("Без звука", "Muted", tr: "Sessiz", tw: "靜音"),
                ];
                let a_modes = [AppAudioMode::TargetAppOnly, AppAudioMode::FullSystem, AppAudioMode::Muted];
                let a_hov = a_modes.iter().position(|m| hov == Some(Hit::AppAudio(*m)));
                let a_rects = widgets::draw_segmented(dc, r_dpi(480, 103, 888, 131, dpi), &a_items, s.springs.audio.value, a_hov, dpi, f_sm, accent);
                for (i, rc) in a_rects.into_iter().enumerate() {
                    hits.push((rc, Hit::AppAudio(a_modes[i])));
                }

                if s.cfg.app_audio == AppAudioMode::TargetAppOnly {
                    let (albl, aico) = if s.selected_audio_app > 0 {
                        if let Some(w) = s.windows.get(s.selected_audio_app - 1) {
                            (format!("{} (PID {})", w.exe, w.pid), s.icons.get_for_window(w.hwnd, &w.exe))
                        } else {
                            (t!("Выберите программу", "Select app", tr: "Program seç", tw: "選擇程式").into(), None)
                        }
                    } else if s.cfg.mode == CaptureMode::Window {
                        if let Some(w) = s.windows.get(s.selected_win) {
                            (
                                format!(
                                    "{}: {} (PID {})",
                                    t!("Авто", "Auto", tr: "Otomatik", tw: "自動"),
                                    w.exe,
                                    w.pid
                                ),
                                s.icons.get_for_window(w.hwnd, &w.exe),
                            )
                        } else {
                            (t!("Выберите программу", "Select app", tr: "Program seç", tw: "選擇程式").into(), None)
                        }
                    } else {
                        (
                            t!(
                                "Авто: весь звук (нажмите для выбора игры)",
                                "Auto: full audio (click to isolate 1 app)",
                                tr: "Otomatik: Tüm sesler (tek oyun seçmek için tıkla)",
                                zh: "自动：全部声音（点击可仅录单个程序）",
                                tw: "自動：全部音訊（點擊可單獨指定程式）",
                                uk: "Авто: увесь звук (натисніть для вибору гри)"
                            )
                            .into(),
                            None,
                        )
                    };
                    let (rc, h) = push(&mut hits, r_dpi(480, 137, 888, 163, dpi), Hit::AudioAppPick);
                    widgets::draw_icon_dropdown(dc, rc, aico, "\u{E767}", &albl, None, h, dpi, f_sm, f_xs, f_ico);
                } else if s.cfg.app_audio == AppAudioMode::FullSystem {
                    let (olbl, obadge) = if s.cfg.output_device_id.is_empty() {
                        let badge = (s.outputs.len() > 1).then_some(t!("Два выхода", "Dual out", tr: "Çift Çıkış", zh: "双输出", tw: "雙輸出", uk: "Два виходи"));
                        (
                            t!(
                                "Авто: все игровые и наушники",
                                "Auto: all game & headset outputs",
                                tr: "Otomatik: Tüm oyun & kulaklık çıkışları",
                                zh: "自动：全部游戏与耳机输出",
                                tw: "自動：全部遊戲與耳機輸出",
                                uk: "Авто: усі ігрові та навушники"
                            )
                            .to_string(),
                            badge,
                        )
                    } else {
                        let name = s
                            .outputs
                            .iter()
                            .find(|d| d.id == s.cfg.output_device_id)
                            .map(|d| d.name.as_str())
                            .unwrap_or(t!("По умолчанию", "Default output", tr: "Varsayılan çıkış", tw: "預設輸出"));
                        (name.to_string(), None)
                    };
                    let (rc, h) = push(&mut hits, r_dpi(480, 137, 888, 163, dpi), Hit::OutputDevPick);
                    widgets::draw_icon_dropdown(dc, rc, None, "\u{E7F5}", &olbl, obadge, h, dpi, f_sm, f_xs, f_ico);
                } else {
                    crate::fill_round(dc, px(480, dpi) as f32, px(137, dpi) as f32, px(408, dpi) as f32, px(26, dpi) as f32, px(7, dpi) as f32, rgb(32, 34, 42), 1.0);
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(146, 152, 170));
                    let info = t!("Звук приложений выключен.", "Application audio track is muted.", tr: "Program ve sistem sesi kaydı devre dışı.", tw: "應用程式音訊已靜音。");
                    DrawTextW(dc, crate::wide(info).as_ptr(), -1, &mut r_dpi(492, 137, 876, 163, dpi), DT_SINGLELINE | DT_VCENTER);
                }

                let app_muted = s.live.app_muted.load(Relaxed);
                let (am_r, am_h) = push(&mut hits, r_dpi(480, 169, 508, 193, dpi), Hit::AppMuteToggle);
                widgets::draw_action_pill(
                    dc,
                    am_r,
                    if app_muted { "\u{E74F}" } else { "\u{E767}" },
                    if app_muted { rgb(146, 40, 38) } else { rgb(38, 40, 50) },
                    rgb(78, 82, 98),
                    if app_muted { rgb(255, 168, 164) } else { rgb(228, 232, 244) },
                    px(6, dpi),
                    f_ico,
                    am_h,
                );
                let av = s.live.app_gain_pct.load(Relaxed);
                SelectObject(dc, f_xs);
                SetTextColor(dc, if app_muted { rgb(255, 130, 125) } else { rgb(206, 212, 226) });
                DrawTextW(dc, crate::wide(&format!("{av}%")).as_ptr(), -1, &mut r_dpi(512, 169, 554, 193, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                let (av_r, av_h) = push(&mut hits, r_dpi(558, 169, 888, 193, dpi), Hit::AppVolSlide);
                widgets::draw_fader(dc, av_r, av as f32 / 150.0, Some(100.0 / 150.0), av_h || s.drag == 1, app_muted, accent, dpi);

                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(120, 126, 144));
                DrawTextW(dc, crate::wide("-48 dB").as_ptr(), -1, &mut r_dpi(480, 196, 522, 212, dpi), DT_SINGLELINE | DT_VCENTER);
                let app_vu = s.live.app_peak_vu.load(Relaxed);
                s.app_hold.update(if app_muted { 0 } else { app_vu }, t_ms);
                widgets::draw_pro_vu(dc, r_dpi(526, 199, 888, 209, dpi), app_vu, &s.app_hold, app_muted, t_ms, dpi, f_xs);

                // Card 5: Optional Microphone Studio
                widgets::draw_glass_card(dc, r_dpi(466, 230, 902, 418, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Микрофон (опционально)", "Microphone (optional)", tr: "Mikrofon (Opsiyonel)", tw: "麥克風（選用）")).as_ptr(), -1, &mut r_dpi(480, 238, 720, 260, dpi), DT_SINGLELINE | DT_VCENTER);
                let mic_on = s.cfg.mic_enabled;
                SelectObject(dc, f_xs);
                SetTextColor(dc, if mic_on { rgb(82, 224, 126) } else { rgb(146, 152, 170) });
                DrawTextW(
                    dc,
                    crate::wide(if mic_on { t!("Вкл", "ON", tr: "Açık", tw: "開") } else { t!("Выкл", "OFF", tr: "Kapalı", tw: "關") }).as_ptr(),
                    -1,
                    &mut r_dpi(780, 238, 842, 260, dpi),
                    DT_SINGLELINE | DT_RIGHT | DT_VCENTER,
                );
                let (msw_r, msw_h) = push(&mut hits, r_dpi(848, 238, 888, 260, dpi), Hit::MicToggle);
                widgets::draw_switch(dc, msw_r, s.springs.mic.value, msw_h, rgb(48, 209, 88));

                if mic_on {
                    let mname = if s.cfg.mic_device_id.is_empty() {
                        s.mics.iter().find(|d| d.default).map(|d| d.name.as_str()).unwrap_or(t!("По умолчанию", "Default mic", tr: "Varsayılan mikrofon", tw: "預設麥克風"))
                    } else {
                        s.mics.iter().find(|d| d.id == s.cfg.mic_device_id).map(|d| d.name.as_str()).unwrap_or(t!("По умолчанию", "Default mic", tr: "Varsayılan mikrofon", tw: "預設麥克風"))
                    };
                    let (md_r, md_h) = push(&mut hits, r_dpi(480, 268, 888, 296, dpi), Hit::MicPick);
                    widgets::draw_icon_dropdown(dc, md_r, None, "\u{E720}", mname, None, md_h, dpi, f_sm, f_xs, f_ico);

                    let mic_muted = s.live.mic_muted.load(Relaxed);
                    let (mm_r, mm_h) = push(&mut hits, r_dpi(480, 303, 508, 327, dpi), Hit::MicMuteToggle);
                    widgets::draw_action_pill(
                        dc,
                        mm_r,
                        if mic_muted { "\u{F781}" } else { "\u{E720}" },
                        if mic_muted { rgb(146, 40, 38) } else { rgb(38, 40, 50) },
                        rgb(78, 82, 98),
                        if mic_muted { rgb(255, 168, 164) } else { rgb(82, 224, 126) },
                        px(6, dpi),
                        f_ico,
                        mm_h,
                    );
                    let mv = s.live.mic_gain_pct.load(Relaxed);
                    SelectObject(dc, f_xs);
                    SetTextColor(dc, if mic_muted { rgb(255, 130, 125) } else { rgb(206, 212, 226) });
                    DrawTextW(dc, crate::wide(&format!("{mv}%")).as_ptr(), -1, &mut r_dpi(512, 303, 554, 327, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                    let (mv_r, mv_h) = push(&mut hits, r_dpi(558, 303, 888, 327, dpi), Hit::MicVolSlide);
                    widgets::draw_fader(dc, mv_r, mv as f32 / 200.0, Some(0.5), mv_h || s.drag == 2, mic_muted, rgb(48, 209, 88), dpi);

                    SelectObject(dc, f_xs);
                    SetTextColor(dc, rgb(120, 126, 144));
                    DrawTextW(dc, crate::wide("-48 dB").as_ptr(), -1, &mut r_dpi(480, 330, 522, 346, dpi), DT_SINGLELINE | DT_VCENTER);
                    let mic_vu = s.live.mic_peak_vu.load(Relaxed);
                    s.mic_hold.update(if mic_muted { 0 } else { mic_vu }, t_ms);
                    widgets::draw_pro_vu(dc, r_dpi(526, 333, 888, 343, dpi), mic_vu, &s.mic_hold, mic_muted, t_ms, dpi, f_xs);

                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(176, 182, 198));
                    DrawTextW(dc, crate::wide(t!("Шумоподавление", "Noise gate", tr: "Gürültü Kapısı", tw: "降噪門檻")).as_ptr(), -1, &mut r_dpi(480, 353, 586, 376, dpi), DT_SINGLELINE | DT_VCENTER);
                    for (i, (ng, lbl)) in [
                        (NoiseGate::Off, t!("Выкл", "Off", tr: "Kapalı", tw: "關")),
                        (NoiseGate::Low, t!("Низк.", "Low", tr: "Düşük", tw: "低")),
                        (NoiseGate::Medium, t!("Средн.", "Medium", tr: "Orta", tw: "中")),
                    ].into_iter().enumerate() {
                        let x = 594 + i as i32 * 100;
                        let (gr, gh) = push(&mut hits, r_dpi(x, 353, x + 94, 376, dpi), Hit::NoiseGate(ng));
                        let on = s.cfg.noise_gate == ng;
                        widgets::draw_action_pill(
                            dc,
                            gr,
                            lbl,
                            if on { rgb(52, 82, 148) } else { rgb(34, 36, 44) },
                            if on { rgb(104, 152, 240) } else { rgb(66, 70, 86) },
                            if on { rgb(255, 255, 255) } else { rgb(176, 182, 198) },
                            px(6, dpi),
                            f_xs,
                            gh,
                        );
                    }
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(206, 212, 228));
                    DrawTextW(dc, crate::wide(t!("Отдельная дорожка .mic.wav", "Save separate .mic.wav stem", tr: "Ayrı .mic.wav ses izi kaydet", tw: "儲存獨立 .mic.wav 音軌")).as_ptr(), -1, &mut r_dpi(480, 384, 836, 408, dpi), DT_SINGLELINE | DT_VCENTER);
                    let (wsw_r, wsw_h) = push(&mut hits, r_dpi(848, 385, 888, 407, dpi), Hit::SeparateWav);
                    widgets::draw_switch(dc, wsw_r, s.springs.wav.value, wsw_h, rgb(64, 128, 255));
                } else {
                    widgets::fill_round_bordered(dc, px(480, dpi) as f32, px(274, dpi) as f32, px(408, dpi) as f32, px(128, dpi) as f32, px(10, dpi) as f32, rgb(20, 22, 28), 1.0, rgb(64, 70, 88), 0.45, 1.0);
                    SelectObject(dc, f_ico_lg);
                    SetTextColor(dc, rgb(88, 196, 122));
                    DrawTextW(dc, crate::wide("\u{EA18}").as_ptr(), -1, &mut r_dpi(480, 288, 888, 318, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                    SelectObject(dc, f_txt);
                    SetTextColor(dc, rgb(228, 232, 244));
                    DrawTextW(dc, crate::wide(t!("Защита приватности активна", "Privacy Lock Active", tr: "Gizlilik Koruması Aktif", tw: "隱私保護啟用中")).as_ptr(), -1, &mut r_dpi(496, 322, 872, 344, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(148, 154, 172));
                    DrawTextW(
                        dc,
                        crate::wide(t!("Пока выключено, устройство микрофона не открывается.\nВключите переключатель сверху для записи голоса.", "Microphone device is never opened while disabled.\nToggle the switch above to record voice.", tr: "Kapalıyken mikrofon aygıtı hiç açılmaz.\nSesini eklemek için sağ üstteki anahtarı aç.", tw: "關閉時絕不會開啟麥克風裝置。\n開啟右上角開關即可錄製語音。")).as_ptr(),
                        -1,
                        &mut r_dpi(496, 346, 872, 390, dpi),
                        DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
                    );
                }

                // Card 6: 2×2 Quick Layer Switches
                widgets::draw_glass_card(dc, r_dpi(466, 428, 902, 566, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Слои записи", "Capture overlays", tr: "Kayıt Katmanları", tw: "錄製圖層")).as_ptr(), -1, &mut r_dpi(480, 435, 888, 454, dpi), DT_SINGLELINE | DT_VCENTER);

                let rows = [
                    (480, 464, 672, 502, t!("Курсор", "Mouse cursor", tr: "Fare İmleci", tw: "滑鼠游標"), s.springs.cur.value, Hit::Cursor),
                    (694, 464, 888, 502, t!("Подсветка кликов", "Click ring", tr: "Tık Halkası", tw: "點擊光環"), s.springs.ring.value, Hit::ClickRing),
                    (480, 512, 672, 550, t!("Без жёлтой рамки", "Hide border", tr: "Kenarlık Gizle", tw: "隱藏邊框"), s.springs.bdr.value, Hit::HideBorder),
                    (694, 512, 888, 550, t!("Скрыть HUD", "Hide HUD", tr: "HUD Gizle", tw: "隱藏 HUD"), s.springs.hud.value, Hit::HideHud),
                ];
                for (l, t_y, rr, b_y, lbl, anim_v, hit) in rows {
                    let row_rc = r_dpi(l, t_y, rr, b_y, dpi);
                    let (_, rhov) = push(&mut hits, row_rc, hit);
                    widgets::fill_round_bordered(
                        dc,
                        row_rc.left as f32,
                        row_rc.top as f32,
                        (row_rc.right - row_rc.left) as f32,
                        (row_rc.bottom - row_rc.top) as f32,
                        px(9, dpi) as f32,
                        if rhov { rgb(40, 42, 52) } else { rgb(32, 34, 42) },
                        1.0,
                        rgb(68, 72, 88),
                        0.45,
                        1.0,
                    );
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(224, 228, 240));
                    DrawTextW(dc, crate::wide(lbl).as_ptr(), -1, &mut r_dpi(l + 12, t_y, rr - 52, b_y, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                    widgets::draw_switch(dc, r_dpi(rr - 48, t_y + 8, rr - 10, b_y - 8, dpi), anim_v, rhov, accent);
                }
            }
            StudioTab::Library => {
                // Header strip
                widgets::draw_glass_card(dc, r_dpi(18, 74, 902, 124, dpi), dpi);
                SelectObject(dc, f_txt);
                SetTextColor(dc, rgb(232, 236, 248));
                DrawTextW(dc, crate::wide(&s.cfg.output_dir.to_string_lossy()).as_ptr(), -1, &mut r_dpi(34, 80, 540, 99, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(148, 156, 176));
                let lib_sub = format!(
                    "{} {} · {free_str} {} (~{est_str})",
                    s.clips.len(),
                    t!("записей", "clips", tr: "klip", tw: "部影片"),
                    t!("свободно", "free", tr: "boş", tw: "可用")
                );
                DrawTextW(dc, crate::wide(&lib_sub).as_ptr(), -1, &mut r_dpi(34, 99, 540, 118, dpi), DT_SINGLELINE | DT_VCENTER);

                let (lr_r, lr_h) = push(&mut hits, r_dpi(558, 84, 646, 114, dpi), Hit::LibRefresh);
                widgets::draw_action_pill(dc, lr_r, t!("↻ Обновить", "↻ Refresh", tr: "↻ Yenile", tw: "↻ 重新整理"), rgb(38, 40, 50), rgb(78, 84, 102), rgb(228, 232, 244), px(8, dpi), f_sm, lr_h);
                let (lp_r, lp_h) = push(&mut hits, r_dpi(654, 84, 764, 114, dpi), Hit::DirPick);
                widgets::draw_action_pill(dc, lp_r, t!("Папка", "Browse", tr: "Klasör Seç", tw: "選擇資料夾"), rgb(38, 40, 50), rgb(78, 84, 102), rgb(228, 232, 244), px(8, dpi), f_sm, lp_h);
                let (lo_r, lo_h) = push(&mut hits, r_dpi(772, 84, 888, 114, dpi), Hit::DirOpen);
                widgets::draw_action_pill(dc, lo_r, t!("Открыть", "Open Folder", tr: "Klasörü Aç", tw: "開啟資料夾"), rgb(48, 78, 140), rgb(96, 142, 232), rgb(255, 255, 255), px(8, dpi), f_sm, lo_h);

                if s.clips.is_empty() {
                    widgets::draw_glass_card(dc, r_dpi(18, 136, 902, 560, dpi), dpi);
                    SelectObject(dc, f_ico_lg);
                    SetTextColor(dc, rgb(100, 108, 130));
                    DrawTextW(dc, crate::wide("\u{E714}").as_ptr(), -1, &mut r_dpi(18, 260, 902, 310, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                    SelectObject(dc, f_title);
                    SetTextColor(dc, rgb(226, 230, 242));
                    DrawTextW(dc, crate::wide(t!("Пока нет записей", "No recordings yet", tr: "Henüz kayıt yok", tw: "尚無錄影檔案")).as_ptr(), -1, &mut r_dpi(18, 316, 902, 344, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(146, 152, 170));
                    DrawTextW(dc, crate::wide(t!("Нажмите «Начать запись» ниже — клипы появятся здесь.", "Click Start Recording below — your clips will appear here.", tr: "Sağ alttan Kaydı Başlat'a bastığında kliplerin burada görünecek.", tw: "點擊下方開始錄製，完成的影片會顯示在這裡。")).as_ptr(), -1, &mut r_dpi(18, 348, 902, 376, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                } else {
                    let start = s.scroll_idx;
                    let end = (start + LIB_VISIBLE_CARDS).min(s.clips.len());
                    for (slot, idx) in (start..end).enumerate() {
                        let y = 134 + slot as i32 * 109;
                        let clip = &s.clips[idx];
                        widgets::draw_glass_card(dc, r_dpi(18, y, 892, y + 101, dpi), dpi);

                        let thumb_rc = r_dpi(28, y + 6, 188, y + 96, dpi);
                        match &clip.meta {
                            ClipMetaState::Ready(m) => {
                                widgets::blit_bgra_rect(dc, thumb_rc, &m.thumb_bgra, THUMB_W as i32, THUMB_H as i32);
                                if m.duration_secs > 0 {
                                    crate::fill_round(dc, px(136, dpi) as f32, px(y + 73, dpi) as f32, px(46, dpi) as f32, px(18, dpi) as f32, px(5, dpi) as f32, rgb(10, 12, 16), 0.85);
                                    SelectObject(dc, f_xs);
                                    SetTextColor(dc, rgb(255, 255, 255));
                                    DrawTextW(dc, crate::wide(&plan::time_text(m.duration_secs)).as_ptr(), -1, &mut r_dpi(136, y + 73, 182, y + 91, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                                }
                            }
                            ClipMetaState::Pending | ClipMetaState::Failed => {
                                widgets::fill_round_bordered(dc, thumb_rc.left as f32, thumb_rc.top as f32, (thumb_rc.right - thumb_rc.left) as f32, (thumb_rc.bottom - thumb_rc.top) as f32, px(6, dpi) as f32, rgb(18, 20, 26), 1.0, rgb(64, 70, 88), 0.5, 1.0);
                                SelectObject(dc, f_ico_lg);
                                SetTextColor(dc, rgb(92, 98, 120));
                                let mut ir = thumb_rc;
                                DrawTextW(dc, crate::wide("\u{E714}").as_ptr(), -1, &mut ir, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                            }
                        }
                        if clip.is_active_recording {
                            crate::fill_round(dc, px(34, dpi) as f32, px(y + 12, dpi) as f32, px(76, dpi) as f32, px(18, dpi) as f32, px(6, dpi) as f32, rgb(212, 46, 42), 0.94);
                            SelectObject(dc, f_xs);
                            SetTextColor(dc, rgb(255, 255, 255));
                            DrawTextW(dc, crate::wide(t!("● ЗАПИСЬ", "● RECORDING", tr: "● KAYITTA", tw: "● 錄製中")).as_ptr(), -1, &mut r_dpi(34, y + 12, 110, y + 30, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                        }
                        if clip.has_mic_wav {
                            crate::fill_round(dc, px(34, dpi) as f32, px(y + 73, dpi) as f32, px(54, dpi) as f32, px(18, dpi) as f32, px(5, dpi) as f32, rgb(34, 126, 68), 0.9);
                            SelectObject(dc, f_xs);
                            SetTextColor(dc, rgb(236, 255, 240));
                            DrawTextW(dc, crate::wide("MIC WAV").as_ptr(), -1, &mut r_dpi(34, y + 73, 88, y + 91, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                        }

                        // Name or inline rename input box
                        if s.editing_clip == Some(idx) {
                            widgets::fill_round_bordered(dc, px(202, dpi) as f32, px(y + 14, dpi) as f32, px(352, dpi) as f32, px(28, dpi) as f32, px(6, dpi) as f32, rgb(14, 16, 24), 1.0, accent, 0.95, 1.5);
                            SelectObject(dc, f_txt);
                            SetTextColor(dc, rgb(255, 255, 255));
                            let disp = format!("{}|", s.rename_buf);
                            DrawTextW(dc, crate::wide(&disp).as_ptr(), -1, &mut r_dpi(210, y + 14, 548, y + 42, dpi), DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                            SelectObject(dc, f_xs);
                            SetTextColor(dc, rgb(135, 198, 255));
                            DrawTextW(dc, crate::wide(t!("Enter сохранить · Esc отмена", "Enter to save · Esc to cancel", tr: "Enter kaydet · Esc iptal", tw: "Enter 儲存 · Esc 取消")).as_ptr(), -1, &mut r_dpi(204, y + 46, 548, y + 64, dpi), DT_SINGLELINE | DT_VCENTER);
                        } else {
                            SelectObject(dc, f_title);
                            SetTextColor(dc, rgb(242, 244, 250));
                            DrawTextW(dc, crate::wide(&clip.stem).as_ptr(), -1, &mut r_dpi(204, y + 16, 554, y + 40, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
                            SelectObject(dc, f_xs);
                            SetTextColor(dc, rgb(146, 152, 170));
                            DrawTextW(dc, crate::wide(&clip.modified_label).as_ptr(), -1, &mut r_dpi(204, y + 42, 554, y + 60, dpi), DT_SINGLELINE | DT_VCENTER);
                        }

                        // Spec chips
                        let specs: Vec<String> = match &clip.meta {
                            ClipMetaState::Ready(m) => {
                                let mut v = Vec::new();
                                if m.width > 0 && m.height > 0 {
                                    v.push(format!("{}×{}", m.width, m.height));
                                }
                                if m.fps > 0 {
                                    v.push(format!("{} FPS", m.fps));
                                }
                                v.push(m.codec_label.into());
                                v.push(library::format_bytes(clip.size_bytes));
                                v
                            }
                            ClipMetaState::Pending => vec![library::format_bytes(clip.size_bytes), t!("Чтение…", "Reading…", tr: "Okunuyor…", tw: "讀取中…").into()],
                            ClipMetaState::Failed => vec![library::format_bytes(clip.size_bytes), t!("Повреждён", "Incomplete", tr: "Eksik/Bozuk", tw: "檔案不完整").into()],
                        };
                        let mut sx = 204;
                        SelectObject(dc, f_xs);
                        for sp in specs {
                            let cw_chip = (sp.chars().count() as i32 * 6 + 18).max(52);
                            crate::fill_round(dc, px(sx, dpi) as f32, px(y + 68, dpi) as f32, px(cw_chip, dpi) as f32, px(20, dpi) as f32, px(5, dpi) as f32, rgb(38, 42, 54), 1.0);
                            SetTextColor(dc, rgb(198, 206, 224));
                            DrawTextW(dc, crate::wide(&sp).as_ptr(), -1, &mut r_dpi(sx, y + 68, sx + cw_chip, y + 88, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                            sx += cw_chip + 6;
                        }

                        // Action buttons
                        let (p_r, p_h) = push(&mut hits, r_dpi(566, y + 34, 638, y + 68, dpi), Hit::ClipPlay(idx));
                        widgets::draw_action_pill(dc, p_r, t!("▶ Откр.", "▶ Play", tr: "▶ Oynat", tw: "▶ 播放"), rgb(42, 128, 72), rgb(82, 202, 118), rgb(255, 255, 255), px(8, dpi), f_sm, p_h);
                        let (cp_r, cp_h) = push(&mut hits, r_dpi(646, y + 34, 738, y + 68, dpi), Hit::ClipCopy(idx));
                        widgets::draw_action_pill(dc, cp_r, t!("Копир.", "Copy", tr: "Kopyala", tw: "複製"), rgb(56, 86, 168), rgb(104, 146, 240), rgb(255, 255, 255), px(8, dpi), f_sm, cp_h);
                        let (rv_r, rv_h) = push(&mut hits, r_dpi(746, y + 34, 812, y + 68, dpi), Hit::ClipReveal(idx));
                        widgets::draw_action_pill(dc, rv_r, t!("Папка", "Show", tr: "Göster", tw: "顯示"), rgb(38, 40, 50), rgb(78, 84, 102), rgb(224, 228, 240), px(8, dpi), f_sm, rv_h);
                        let (rn_r, rn_h) = push(&mut hits, r_dpi(818, y + 34, 850, y + 68, dpi), Hit::ClipRename(idx));
                        widgets::draw_action_pill(dc, rn_r, "\u{E70F}", rgb(38, 40, 50), rgb(78, 84, 102), rgb(224, 228, 240), px(8, dpi), f_ico, rn_h);
                        let (dl_r, dl_h) = push(&mut hits, r_dpi(856, y + 34, 884, y + 68, dpi), Hit::ClipDelete(idx));
                        widgets::draw_action_pill(dc, dl_r, "\u{E74D}", if dl_h { rgb(196, 48, 44) } else { rgb(52, 34, 38) }, rgb(146, 68, 72), rgb(255, 164, 160), px(8, dpi), f_ico, false);
                    }

                    // Scrollbar track
                    if s.clips.len() > LIB_VISIBLE_CARDS {
                        let track_h = 428.0f32;
                        let thumb_h = (track_h * (LIB_VISIBLE_CARDS as f32 / s.clips.len() as f32)).max(34.0);
                        let max_sc = (s.clips.len() - LIB_VISIBLE_CARDS) as f32;
                        let thumb_y = 134.0 + (track_h - thumb_h) * (s.scroll_idx as f32 / max_sc);
                        crate::fill_round(dc, px(897, dpi) as f32, px(134, dpi) as f32, px(4, dpi) as f32, px(428, dpi) as f32, 2.0, rgb(32, 34, 42), 1.0);
                        crate::fill_round(dc, px(897, dpi) as f32, px(thumb_y as i32, dpi) as f32, px(4, dpi) as f32, px(thumb_h as i32, dpi) as f32, 2.0, rgb(104, 114, 138), 1.0);
                    }
                }
            }
            StudioTab::Settings => {
                // Card A: Workflow & Laptop Power Automation
                widgets::draw_glass_card(dc, r_dpi(18, 74, 452, 350, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Автоматизация и питание", "Workflow & Power Automation", tr: "İş Akışı & Laptop Güç Yönetimi", tw: "工作流程與電源自動化")).as_ptr(), -1, &mut r_dpi(34, 83, 436, 104, dpi), DT_SINGLELINE | DT_VCENTER);

                let (ac_r, ac_h) = push(&mut hits, r_dpi(34, 109, 436, 161, dpi), Hit::AutoCopy);
                widgets::fill_round_bordered(dc, ac_r.left as f32, ac_r.top as f32, (ac_r.right - ac_r.left) as f32, (ac_r.bottom - ac_r.top) as f32, px(10, dpi) as f32, if ac_h { rgb(38, 40, 50) } else { rgb(31, 33, 41) }, 1.0, rgb(68, 72, 88), 0.45, 1.0);
                SelectObject(dc, f_txt);
                SetTextColor(dc, rgb(236, 240, 248));
                DrawTextW(dc, crate::wide(t!("Копировать в буфер после записи", "Auto-copy clip after recording", tr: "Kayıt bitince otomatik panoya kopyala", tw: "錄影完成自動複製到剪貼簿")).as_ptr(), -1, &mut r_dpi(48, 115, 376, 136, dpi), DT_SINGLELINE | DT_VCENTER);
                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(146, 152, 170));
                DrawTextW(dc, crate::wide(t!("Сразу вставляйте видео через Ctrl+V в Discord.", "Paste video immediately into Discord with Ctrl+V.", tr: "Discord / Telegram'a anında Ctrl+V ile yapıştır.", tw: "可立即以 Ctrl+V 貼至 Discord。")).as_ptr(), -1, &mut r_dpi(48, 136, 376, 154, dpi), DT_SINGLELINE | DT_VCENTER);
                widgets::draw_switch(dc, r_dpi(386, 124, 424, 146, dpi), s.springs.auto_copy.value, ac_h, accent);

                let (kp_r, kp_h) = push(&mut hits, r_dpi(34, 167, 436, 219, dpi), Hit::KeepStudio);
                widgets::fill_round_bordered(dc, kp_r.left as f32, kp_r.top as f32, (kp_r.right - kp_r.left) as f32, (kp_r.bottom - kp_r.top) as f32, px(10, dpi) as f32, if kp_h { rgb(38, 40, 50) } else { rgb(31, 33, 41) }, 1.0, rgb(68, 72, 88), 0.45, 1.0);
                SelectObject(dc, f_txt);
                SetTextColor(dc, rgb(236, 240, 248));
                DrawTextW(dc, crate::wide(t!("Сворачивать вместо закрытия", "Minimize Studio while recording", tr: "Kayıt başlayınca Stüdyo'yu küçült", tw: "錄製時最小化而非關閉")).as_ptr(), -1, &mut r_dpi(48, 173, 376, 194, dpi), DT_SINGLELINE | DT_VCENTER);
                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(146, 152, 170));
                DrawTextW(dc, crate::wide(t!("Новый клип сразу появится в «Клипах».", "New clip shows up automatically inside Clips.", tr: "Kapatmak yerine küçültür, bitince Kliplerim güncellenir.", tw: "完成後自動出現在片段列表。")).as_ptr(), -1, &mut r_dpi(48, 194, 376, 212, dpi), DT_SINGLELINE | DT_VCENTER);
                widgets::draw_switch(dc, r_dpi(386, 182, 424, 204, dpi), s.springs.keep_studio.value, kp_h, accent);

                let (ec_r, ec_h) = push(&mut hits, r_dpi(34, 225, 436, 281, dpi), Hit::BatteryEcoToggle);
                widgets::fill_round_bordered(dc, ec_r.left as f32, ec_r.top as f32, (ec_r.right - ec_r.left) as f32, (ec_r.bottom - ec_r.top) as f32, px(10, dpi) as f32, if ec_h { rgb(38, 42, 52) } else { rgb(31, 34, 42) }, 1.0, if s.bat.on_battery() && s.cfg.battery_eco { rgb(76, 198, 128) } else { rgb(68, 72, 88) }, 0.50, 1.0);
                SelectObject(dc, f_txt);
                SetTextColor(dc, rgb(236, 240, 248));
                DrawTextW(dc, crate::wide(t!("Эко-защита батареи ноутбука", "Smart Laptop Battery Eco Guard", tr: "Laptop Pil & Akıllı Eko Koruması", tw: "筆電電池智慧節能保護")).as_ptr(), -1, &mut r_dpi(48, 231, 376, 252, dpi), DT_SINGLELINE | DT_VCENTER);
                let (hw_sub, hw_col) = if !s.bat.has_battery {
                    (
                        t!("ПК от сети (батарея не найдена · 100% мощность)", "Desktop AC detected (no battery · 100% uncapped)", tr: "Masaüstü güç algılandı (Pil yok · %100 tam performans)", tw: "偵測到桌機電源（無電池 · 100% 全速）").to_string(),
                        rgb(126, 204, 162),
                    )
                } else if s.bat.ac_online {
                    let p = s.bat.percent.unwrap_or(100);
                    (
                        tf!("Ноутбук: {p}% · от сети (без лимитов FPS)", "Laptop battery: {p}% · AC power (uncapped FPS)", tr: "Laptop pili algılandı: %{p} · Şarjda (Tam güç)", tw: "偵測到筆電電池：{p}% · 已接電源（無限制）"),
                        rgb(122, 224, 152),
                    )
                } else {
                    let p = s.bat.percent.unwrap_or(100);
                    let line = if let Some((h, m)) = s.bat.remaining_hm() {
                        tf!("От батареи: {p}% (~{h}ч {m}м) · Эко 60 FPS", "On battery: {p}% (~{h}h {m}m) · Eco 60 FPS", tr: "Pilde: %{p} (~{h} sa {m} dk) · Eko 60 FPS aktif", tw: "使用電池：{p}%（約 {h}小時 {m}分）· 節能 60 FPS")
                    } else {
                        tf!("От батареи: {p}% · Эко 60 FPS и автосохранение ≤5%", "On battery: {p}% · Eco 60 FPS & ≤5% auto-save", tr: "Pilde: %{p} · Eko 60 FPS & ≤%5 güvenli oto-kayıt", tw: "使用電池：{p}% · 節能 60 FPS 與 ≤5% 自動存檔")
                    };
                    (line, if s.bat.is_low() { rgb(255, 196, 72) } else { rgb(146, 232, 174) })
                };
                SelectObject(dc, f_xs);
                SetTextColor(dc, hw_col);
                DrawTextW(dc, crate::wide(&hw_sub).as_ptr(), -1, &mut r_dpi(48, 253, 376, 274, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                widgets::draw_switch(dc, r_dpi(386, 242, 424, 264, dpi), s.springs.battery_eco.value, ec_h, rgb(48, 209, 88));

                SelectObject(dc, f_sm);
                SetTextColor(dc, rgb(206, 212, 226));
                DrawTextW(dc, crate::wide(t!("Обратный отсчёт перед стартом", "Countdown before recording", tr: "Başlangıç Geri Sayımı", tw: "開始前倒數")).as_ptr(), -1, &mut r_dpi(36, 287, 434, 306, dpi), DT_SINGLELINE | DT_VCENTER);
                for (i, (cd, lbl)) in [
                    (Countdown::Off, t!("Нет", "Off", tr: "Yok", tw: "關閉")),
                    (Countdown::Sec3, t!("3 сек", "3 s", tr: "3 sn", tw: "3 秒")),
                    (Countdown::Sec5, t!("5 сек", "5 s", tr: "5 sn", tw: "5 秒")),
                ].into_iter().enumerate() {
                    let x = 34 + i as i32 * 136;
                    let (cr, chov) = push(&mut hits, r_dpi(x, 310, x + 130, 338, dpi), Hit::Countdown(cd));
                    let on = s.cfg.countdown == cd;
                    widgets::draw_action_pill(
                        dc,
                        cr,
                        lbl,
                        if on { accent } else { rgb(34, 36, 44) },
                        if on { rgb(255, 255, 255) } else { rgb(68, 72, 88) },
                        if on { rgb(255, 255, 255) } else { rgb(200, 206, 222) },
                        px(8, dpi),
                        f_sm,
                        chov,
                    );
                }

                // Card B: Storage & Capacity Analyzer
                widgets::draw_glass_card(dc, r_dpi(18, 360, 452, 566, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Хранилище и ёмкость", "Storage & Capacity", tr: "Depolama & Kapasite Analizi", tw: "儲存空間與容量")).as_ptr(), -1, &mut r_dpi(34, 369, 436, 390, dpi), DT_SINGLELINE | DT_VCENTER);
                crate::fill_round(dc, px(34, dpi) as f32, px(396, dpi) as f32, px(402, dpi) as f32, px(30, dpi) as f32, px(8, dpi) as f32, rgb(18, 19, 25), 1.0);
                SelectObject(dc, f_sm);
                SetTextColor(dc, rgb(224, 228, 242));
                DrawTextW(dc, crate::wide(&s.cfg.output_dir.to_string_lossy()).as_ptr(), -1, &mut r_dpi(46, 396, 424, 426, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

                let (dp_r, dp_h) = push(&mut hits, r_dpi(34, 434, 230, 464, dpi), Hit::DirPick);
                widgets::draw_action_pill(dc, dp_r, t!("Выбрать папку", "Browse Folder", tr: "Klasör Seç", tw: "選擇資料夾"), rgb(38, 40, 50), rgb(78, 84, 102), rgb(228, 232, 244), px(8, dpi), f_sm, dp_h);
                let (do_r, do_h) = push(&mut hits, r_dpi(240, 434, 436, 464, dpi), Hit::DirOpen);
                widgets::draw_action_pill(dc, do_r, t!("Открыть папку", "Open Folder", tr: "Klasörü Aç", tw: "開啟資料夾"), rgb(48, 78, 140), rgb(96, 142, 232), rgb(255, 255, 255), px(8, dpi), f_sm, do_h);

                SelectObject(dc, f_title);
                SetTextColor(dc, rgb(108, 224, 146));
                DrawTextW(dc, crate::wide(&format!("{free_str} {}", t!("свободно", "free", tr: "boş alan", tw: "可用空間"))).as_ptr(), -1, &mut r_dpi(34, 476, 436, 503, dpi), DT_SINGLELINE | DT_VCENTER);
                SelectObject(dc, f_sm);
                SetTextColor(dc, rgb(176, 182, 198));
                let cap_line = format!("{} ~{est_str} ({mb_per_min} {})", t!("Оценочное время записи:", "Est. recording time:", tr: "Mevcut kalitede tahmini kayıt:", tw: "預估可錄製時間："), t!("МБ/мин", "MB/min", tr: "MB/dk", tw: "MB/分"));
                DrawTextW(dc, crate::wide(&cap_line).as_ptr(), -1, &mut r_dpi(34, 504, 436, 526, dpi), DT_SINGLELINE | DT_VCENTER);
                // Visual storage headroom indicator bar (scaled up to 250 GB display gauge)
                let free_gb = s.disk_cache.map_or(0.0, |(b, _)| b as f32 / (1024.0 * 1024.0 * 1024.0));
                let gauge = (free_gb / 250.0).clamp(0.05, 1.0);
                let gcol = if free_gb < 10.0 { rgb(255, 69, 58) } else if free_gb < 40.0 { rgb(255, 214, 10) } else { rgb(48, 209, 88) };
                crate::fill_round(dc, px(34, dpi) as f32, px(536, dpi) as f32, px(402, dpi) as f32, px(8, dpi) as f32, 4.0, rgb(18, 20, 26), 1.0);
                crate::fill_round(dc, px(34, dpi) as f32, px(536, dpi) as f32, px((402.0 * gauge) as i32, dpi) as f32, px(8, dpi) as f32, 4.0, gcol, 0.92);

                // Card C: Shortcuts Guide
                widgets::draw_glass_card(dc, r_dpi(466, 74, 902, 566, dpi), dpi);
                SelectObject(dc, f_sec);
                SetTextColor(dc, rgb(192, 198, 214));
                DrawTextW(dc, crate::wide(t!("Горячие клавиши и советы", "Keyboard Shortcuts & Tips", tr: "Klavye Kısayolları & İpuçları", tw: "快捷鍵與技巧")).as_ptr(), -1, &mut r_dpi(484, 86, 886, 110, dpi), DT_SINGLELINE | DT_VCENTER);

                let shortcuts = [
                    ("Win + Shift + R", t!("Начать / остановить запись", "Start / stop recording", tr: "Kaydı başlat / durdur", tw: "開始 / 停止錄製")),
                    ("Ctrl + Shift + M", t!("Выключить / включить микрофон", "Mute / unmute microphone", tr: "Mikrofonu sustur / aç", tw: "麥克風靜音 / 開啟")),
                    ("Space", t!("Старт / стоп внутри Студии", "Start / stop inside Studio", tr: "Stüdyo içinde başlat / durdur", tw: "在錄製室內開始 / 停止")),
                    ("F1 · F2 · F3", t!("Переключение вкладок", "Switch Studio tabs", tr: "Stüdyo / Kliplerim / Gelişmiş", tw: "切換分頁")),
                    (t!("Колесо", "Scroll", tr: "Tekerlek", tw: "滾輪"), t!("Точная громкость ±5%", "Fine volume step ±5%", tr: "Ses kaydırıcısında ±5% ayar", tw: "音量微調 ±5%")),
                    (t!("ПКМ", "Right-Click", tr: "Sağ Tık", tw: "右鍵"), t!("Сброс громкости к 100%", "Reset volume to 100%", tr: "Ses seviyesini %100 sıfırla", tw: "音量重設為 100%")),
                    ("Ctrl + V", t!("Вставить клип в Discord", "Paste copied clip in Discord", tr: "Kopyalanan klibi Discord'a yapıştır", tw: "將片段貼到 Discord")),
                ];
                for (i, (key, desc)) in shortcuts.iter().enumerate() {
                    let ry = 128 + i as i32 * 52;
                    widgets::fill_round_bordered(dc, px(482, dpi) as f32, px(ry, dpi) as f32, px(404, dpi) as f32, px(42, dpi) as f32, px(9, dpi) as f32, rgb(31, 33, 41), 1.0, rgb(66, 70, 86), 0.4, 1.0);
                    let kw = widgets::draw_keycap(dc, px(494, dpi), px(ry + 9, dpi), px(24, dpi), key, dpi, f_xs);
                    SelectObject(dc, f_sm);
                    SetTextColor(dc, rgb(214, 220, 234));
                    let mut dr = RECT { left: px(494, dpi) + kw + px(12, dpi), top: px(ry, dpi), right: px(874, dpi), bottom: px(ry + 42, dpi) };
                    DrawTextW(dc, crate::wide(desc).as_ptr(), -1, &mut dr, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                }

                SelectObject(dc, f_xs);
                SetTextColor(dc, rgb(120, 178, 138));
                DrawTextW(
                    dc,
                    crate::wide(t!("✓ Чистый Rust · Без NVIDIA · 100% совместимо с Vanguard · VFR без лимита FPS", "✓ Pure Rust · Zero NVIDIA · 100% Vanguard-safe · Uncapped VFR engine", tr: "✓ Saf Rust · Sıfır NVIDIA · %100 Vanguard uyumlu · Sınırsız VFR motoru", tw: "✓ 純 Rust · 免 NVIDIA · 100% Vanguard 相容 · 無限制 VFR 引擎")).as_ptr(),
                    -1,
                    &mut r_dpi(484, 514, 886, 548, dpi),
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                );
            }
        }

        // ── Persistent Bottom Transport Bar ───────────────────────────────────
        let fbg = CreateSolidBrush(rgb(20, 21, 28));
        FillRect(dc, &RECT { left: 0, top: px(576, dpi), right: cw, bottom: ch }, fbg);
        DeleteObject(fbg);
        let fline = CreateSolidBrush(rgb(56, 60, 76));
        FillRect(dc, &RECT { left: 0, top: px(576, dpi), right: cw, bottom: px(577, dpi) }, fline);
        DeleteObject(fline);

        let toast_active = s.toast.as_ref().filter(|ts| t_ms < ts.until_ms).map(|ts| (ts.text.as_str(), ts.ok));
        if let Some((ttxt, tok)) = toast_active {
            widgets::draw_toast(dc, r_dpi(20, 589, 512, 625, dpi), ttxt, tok, dpi, f_sm);
        } else {
            let fps_part = if eco_active {
                format!("🔋 {}", fps_display_text(eff_fps))
            } else {
                fps_display_text(eff_fps).to_string()
            };
            let sum = format!(
                "{rw}×{rh} · {fps_part} · {} · {} · {free_str} {}",
                codec_short_text(s.cfg.codec),
                match s.cfg.app_audio {
                    AppAudioMode::TargetAppOnly => t!("Звук окна", "App Audio", tr: "Program Sesi", tw: "程式音訊"),
                    AppAudioMode::FullSystem => t!("Система", "System Audio", tr: "Sistem Sesi", tw: "系統音訊"),
                    AppAudioMode::Muted => t!("Без звука", "No Audio", tr: "Sessiz", tw: "靜音"),
                },
                t!("своб.", "free", tr: "Boş", tw: "可用")
            );
            SelectObject(dc, f_sm);
            SetTextColor(dc, if eco_active { rgb(148, 232, 178) } else { rgb(168, 174, 192) });
            DrawTextW(dc, crate::wide(&sum).as_ptr(), -1, &mut r_dpi(22, 586, 516, 628, dpi), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }

        if rec_on {
            let live_fps = super::active_live_fps();
            let timer_str = if s.cfg.fps.is_unlimited() && live_fps > 0 {
                format!("● {} · {live_fps} FPS", plan::time_text(super::active_elapsed_secs()))
            } else {
                format!("● {}", plan::time_text(super::active_elapsed_secs()))
            };
            widgets::fill_round_bordered(dc, px(526, dpi) as f32, px(588, dpi) as f32, px(142, dpi) as f32, px(38, dpi) as f32, px(10, dpi) as f32, rgb(32, 24, 28), 1.0, if rec_paused { rgb(255, 159, 10) } else { rgb(225, 52, 44) }, 0.75, 1.0);
            SelectObject(dc, f_txt);
            SetTextColor(dc, if rec_paused { rgb(255, 188, 68) } else { rgb(255, 118, 112) });
            DrawTextW(dc, crate::wide(&timer_str).as_ptr(), -1, &mut r_dpi(526, 588, 668, 626, dpi), DT_SINGLELINE | DT_CENTER | DT_VCENTER);

            let (pr_r, pr_h) = push(&mut hits, r_dpi(676, 588, 718, 626, dpi), Hit::PauseResume);
            widgets::draw_action_pill(dc, pr_r, if rec_paused { "\u{E768}" } else { "\u{E769}" }, rgb(40, 42, 52), rgb(84, 88, 108), if rec_paused { rgb(255, 178, 52) } else { rgb(245, 246, 252) }, px(10, dpi), f_ico, pr_h);
            let mm = s.live.mic_muted.load(Relaxed);
            let (mr_r, mr_h) = push(&mut hits, r_dpi(726, 588, 768, 626, dpi), Hit::MicMuteToggle);
            widgets::draw_action_pill(dc, mr_r, if mm { "\u{F781}" } else { "\u{E720}" }, if mm { rgb(146, 40, 38) } else { rgb(40, 42, 52) }, rgb(84, 88, 108), if mm { rgb(255, 168, 164) } else { rgb(82, 224, 126) }, px(10, dpi), f_ico, mr_h);
            let (st_r, st_h) = push(&mut hits, r_dpi(776, 588, 900, 626, dpi), Hit::StartStop);
            widgets::draw_action_pill(dc, st_r, t!("■ Стоп", "■ Stop", tr: "■ Durdur", tw: "■ 停止"), rgb(206, 46, 42), rgb(255, 118, 112), rgb(255, 255, 255), px(11, dpi), f_title, st_h);
        } else {
            let (cta_r, cta_h) = push(&mut hits, r_dpi(686, 586, 900, 630, dpi), Hit::StartStop);
            widgets::draw_action_pill(
                dc,
                cta_r,
                t!("● Начать запись", "● Start Recording", tr: "● Kaydı Başlat", tw: "● 開始錄製"),
                rgb(225, 52, 44),
                rgb(255, 126, 118),
                rgb(255, 255, 255),
                px(12, dpi),
                f_title,
                cta_h,
            );
        }

        s.hits = hits;
        let _ = nom_fps;
        s.last_vu = (
            s.live.app_peak_vu.load(Relaxed),
            s.live.mic_peak_vu.load(Relaxed),
            rec_on,
            rec_paused,
            if rec_on { super::active_elapsed_secs() } else { 0 },
        );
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

unsafe fn popup_preset(hw: HWND, rc: RECT) -> Option<StudioPreset> {
    let items = [
        t!("🎮 Игра · Без лимита FPS · HEVC · Звук игры", "🎮 Gaming · Unlimited FPS · HEVC · App Audio", tr: "🎮 Oyun · Sınırsız FPS · HEVC · Sadece Oyun Sesi", tw: "🎮 遊戲 · 無限制 FPS · HEVC · 程式音訊").to_string(),
        t!("🖥 Рабочий стол · 60 FPS · Мик. + Клики", "🖥 Desktop / Guide · 60 FPS · Mic + Clicks", tr: "🖥 Masaüstü / Rehber · 60 FPS · Mik + Tık Halkası", tw: "🖥 桌面教學 · 60 FPS · 麥克風 + 點擊光環").to_string(),
        t!("💬 Клип Discord · 60 FPS · Автокопирование", "💬 Discord Clip · 60 FPS · Auto-copy Clipboard", tr: "💬 Discord Klip · 60 FPS · Otomatik Panoya Kopyala", tw: "💬 Discord 片段 · 60 FPS · 自動複製").to_string(),
        t!("💻 Ноутбук / Эко · 60 FPS · Защита батареи", "💻 Laptop / Battery Saver · 60 FPS · Smart Eco", tr: "💻 Laptop / Pil Tasarrufu · 60 FPS · Akıllı Eko", tw: "💻 筆電省電 · 60 FPS · 智慧節能").to_string(),
    ];
    match popup_pick(hw, rc, &items, usize::MAX)? {
        0 => Some(StudioPreset::GamingUnlimited),
        1 => Some(StudioPreset::DesktopGuide60),
        2 => Some(StudioPreset::DiscordClip),
        _ => Some(StudioPreset::LaptopEco),
    }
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

fn reset_slider(hit: Hit) {
    try_with_st_mut(|s| match hit {
        Hit::AppVolSlide => {
            s.cfg.app_volume_pct = 100;
            s.cfg.app_muted = false;
            s.live.app_gain_pct.store(100, Relaxed);
            s.live.app_muted.store(false, Relaxed);
            s.cfg.save();
            set_toast(s, t!("Громкость программы: 100%", "App volume reset to 100%", tr: "Program sesi %100 sıfırlandı", tw: "程式音量已重設為 100%"), true);
        }
        Hit::MicVolSlide => {
            s.cfg.mic_volume_pct = 100;
            s.live.mic_gain_pct.store(100, Relaxed);
            s.live.mic_muted.store(false, Relaxed);
            s.cfg.save();
            set_toast(s, t!("Громкость микрофона: 100%", "Mic volume reset to 100%", tr: "Mikrofon sesi %100 sıfırlandı", tw: "麥克風音量已重設為 100%"), true);
        }
        _ => {}
    });
}

fn handle_rename_char(ch: char) -> bool {
    try_with_st_mut(|s| {
        if s.editing_clip.is_none() {
            return false;
        }
        if !ch.is_control() && !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && s.rename_buf.chars().count() < 80 {
            s.rename_buf.push(ch);
            return true;
        }
        false
    })
    .unwrap_or(false)
}

fn handle_rename_key(vk: u16) -> bool {
    try_with_st_mut(|s| {
        let Some(idx) = s.editing_clip else { return false };
        match vk {
            VK_BACK => {
                s.rename_buf.pop();
                true
            }
            VK_ESCAPE => {
                s.editing_clip = None;
                s.rename_buf.clear();
                true
            }
            VK_RETURN => {
                let target_opt = s.clips.get(idx).map(|c| c.path.clone());
                let new_name = s.rename_buf.clone();
                s.editing_clip = None;
                s.rename_buf.clear();
                if let Some(old_path) = target_opt {
                    match library::rename_clip_pair(&old_path, &new_name) {
                        Ok(new_path) => {
                            s.thumbs.invalidate_path(&old_path);
                            refresh_library(s);
                            set_toast(s, format!("✓ {}", new_path.file_stem().unwrap_or_default().to_string_lossy()), true);
                        }
                        Err(err) => {
                            set_toast(s, err, false);
                        }
                    }
                }
                true
            }
            _ => false,
        }
    })
    .unwrap_or(false)
}

/// Phase A of click dispatch: updates state under `ST` borrow and returns any modal/Win32 action
/// to run AFTER the `RefCell` borrow has been dropped (`v0.9.1` crash-proof guarantee).
unsafe fn prepare_click_action(hw: HWND, rc: RECT, hit: Hit) -> StudioAction {
    try_with_st_mut(|s| match hit {
        Hit::Tab(tab) => {
            s.tab = tab;
            if tab != StudioTab::Library {
                s.editing_clip = None;
                s.rename_buf.clear();
            } else {
                refresh_library(s);
            }
            sync_preview_target(s);
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::PresetBtn => StudioAction::PickPreset { rc },
        Hit::Minimize => StudioAction::Minimize,
        Hit::Close => StudioAction::Close,
        Hit::Mode(m) => {
            s.cfg.mode = m;
            s.cfg.save();
            restart_probe(s);
            sync_preview_target(s);
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::WinRefresh => {
            s.windows = audio::list_audio_target_apps();
            s.outputs = audio_devices(false);
            s.mics = audio_devices(true);
            s.monitors = list_monitors();
            s.icons.clear();
            s.selected_win = 0;
            restart_probe(s);
            sync_preview_target(s);
            set_toast(s, t!("Источники обновлены", "Sources refreshed", tr: "Kaynaklar yenilendi", tw: "來源已重新整理"), true);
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
            s.disk_last_ms = 0;
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::Quality(q) => {
            s.cfg.quality = q;
            s.cfg.save();
            s.disk_last_ms = 0;
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::Codec(c) => {
            s.cfg.codec = c;
            s.cfg.save();
            s.disk_last_ms = 0;
            StudioAction::None
        }
        Hit::AppAudio(am) => {
            s.cfg.app_audio = am;
            s.cfg.save();
            restart_probe(s);
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::AudioAppPick => {
            let mut names = vec![t!("Авто (окно записи)", "Auto (recorded window)", tr: "Otomatik (kayıt penceresi)", tw: "自動（錄製視窗）").to_string()];
            names.extend(s.windows.iter().map(|w| format!("{} — {} (PID {})", w.exe, w.title, w.pid)));
            StudioAction::PickAudioApp { rc, names, current: s.selected_audio_app }
        }
        Hit::AppMuteToggle => {
            let next = !s.live.app_muted.load(Relaxed);
            s.live.app_muted.store(next, Relaxed);
            s.cfg.app_muted = next;
            s.cfg.save();
            super::toggle_app_mute_local();
            StudioAction::None
        }
        Hit::AppVolSlide => {
            s.drag = 1;
            StudioAction::SetCapture(1)
        }
        Hit::MicToggle => {
            s.cfg.mic_enabled = !s.cfg.mic_enabled;
            s.cfg.save();
            restart_probe(s);
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::MicMuteToggle => {
            let next = !s.live.mic_muted.load(Relaxed);
            s.live.mic_muted.store(next, Relaxed);
            super::toggle_mic_mute_local();
            StudioAction::None
        }
        Hit::OutputDevPick => {
            let mut names = vec![
                t!(
                    "Авто: все игровые и наушники",
                    "Auto: all game & headset outputs",
                    tr: "Otomatik: Tüm oyun & kulaklık çıkışları",
                    zh: "自动：全部游戏与耳机输出",
                    tw: "自動：全部遊戲與耳機輸出",
                    uk: "Авто: усі ігрові та навушники"
                )
                .to_string(),
            ];
            names.extend(s.outputs.iter().map(|d| d.name.clone()));
            let cur = if s.cfg.output_device_id.is_empty() {
                0
            } else {
                s.outputs.iter().position(|d| d.id == s.cfg.output_device_id).map_or(0, |i| i + 1)
            };
            StudioAction::PickOutputDev { rc, names, current: cur }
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
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::Cursor => {
            s.cfg.show_cursor = !s.cfg.show_cursor;
            s.cfg.save();
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::ClickRing => {
            s.cfg.click_highlight = !s.cfg.click_highlight;
            s.cfg.save();
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::HideBorder => {
            s.cfg.hide_yellow_border = !s.cfg.hide_yellow_border;
            s.cfg.save();
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::HideHud => {
            s.cfg.hide_hud_in_video = !s.cfg.hide_hud_in_video;
            s.cfg.save();
            trigger_anim(hw, s);
            StudioAction::SetAffinity(s.cfg.hide_hud_in_video)
        }
        Hit::AutoCopy => {
            s.cfg.auto_copy_clipboard = !s.cfg.auto_copy_clipboard;
            s.cfg.save();
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::KeepStudio => {
            s.cfg.keep_studio_on_record = !s.cfg.keep_studio_on_record;
            s.cfg.save();
            trigger_anim(hw, s);
            StudioAction::None
        }
        Hit::BatteryEcoToggle => {
            s.cfg.battery_eco = !s.cfg.battery_eco;
            s.cfg.save();
            s.disk_last_ms = 0;
            trigger_anim(hw, s);
            let msg = if s.cfg.battery_eco {
                t!("🔋 Эко-защита батареи включена (60 FPS от батареи)", "🔋 Laptop Battery Eco enabled (60 FPS on battery)", tr: "🔋 Laptop Pil Eko Koruması: Açık (Pilde 60 FPS)", tw: "🔋 已啟用筆電電池節能保護（電池 60 FPS）")
            } else {
                t!("⚡ Эко-защита батареи выключена (полная мощность)", "⚡ Laptop Battery Eco disabled (uncapped on battery)", tr: "⚡ Laptop Pil Eko Koruması: Kapalı (Pilde tam güç)", tw: "⚡ 已停用筆電電池節能保護（全速）")
            };
            set_toast(s, msg, true);
            StudioAction::None
        }
        Hit::Countdown(cd) => {
            s.cfg.countdown = cd;
            s.cfg.save();
            StudioAction::None
        }
        Hit::LibRefresh => {
            refresh_library(s);
            set_toast(s, t!("Список обновлён", "Clips refreshed", tr: "Klipler yenilendi", tw: "片段已重新整理"), true);
            StudioAction::None
        }
        Hit::ClipPlay(i) => s.clips.get(i).map_or(StudioAction::None, |c| StudioAction::PlayClip { path: c.path.clone() }),
        Hit::ClipCopy(i) => s.clips.get(i).map_or(StudioAction::None, |c| StudioAction::CopyClip { path: c.path.clone() }),
        Hit::ClipReveal(i) => s.clips.get(i).map_or(StudioAction::None, |c| StudioAction::RevealClip { path: c.path.clone() }),
        Hit::ClipRename(i) => {
            if let Some(c) = s.clips.get(i) {
                s.editing_clip = Some(i);
                s.rename_buf = c.stem.clone();
            }
            StudioAction::None
        }
        Hit::ClipDelete(i) => s.clips.get(i).filter(|c| !c.is_active_recording).map_or(StudioAction::None, |c| StudioAction::RecycleClip { path: c.path.clone() }),
        Hit::DirPick => StudioAction::PickDir { current: s.cfg.output_dir.clone() },
        Hit::DirOpen => StudioAction::OpenDir { path: s.cfg.output_dir.clone() },
        Hit::PauseResume => StudioAction::PauseResume,
        Hit::StartStop => {
            if super::running() {
                StudioAction::StopRecording
            } else if s.cfg.mode == CaptureMode::Region {
                StudioAction::StartRegion { cfg: s.cfg.clone(), audio_pid: audio_target_pid(s), keep_studio: s.cfg.keep_studio_on_record }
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
                        return StudioAction::StartRecording {
                            cfg: s.cfg.clone(),
                            target_hwnd: Some(w.hwnd),
                            audio_pid,
                            rect: m.rect,
                            hmon: m.hmon,
                            hz: m.hz,
                            keep_studio: s.cfg.keep_studio_on_record,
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
                    keep_studio: s.cfg.keep_studio_on_record,
                }
            } else {
                StudioAction::None
            }
        }
    })
    .unwrap_or(StudioAction::None)
}

fn apply_picker_result(hw: HWND, res: PickerResult, allow_probe: bool) {
    try_with_st_mut(|s| match res {
        PickerResult::Preset(p) => {
            s.cfg.apply_preset(p);
            s.live.app_muted.store(s.cfg.app_muted, Relaxed);
            s.cfg.save();
            s.disk_last_ms = 0;
            if allow_probe {
                restart_probe(s);
            }
            sync_preview_target(s);
            trigger_anim(hw, s);
            let lbl = match p {
                StudioPreset::GamingUnlimited => t!("Профиль: Игра (без лимита FPS)", "Preset: Gaming (Unlimited FPS)", tr: "🎮 Oyun profili uygulandı (Sınırsız FPS)", tw: "已套用遊戲預設（無限制 FPS）"),
                StudioPreset::DesktopGuide60 => t!("Профиль: Рабочий стол (60 FPS)", "Preset: Desktop / Guide (60 FPS)", tr: "🖥 Masaüstü / Rehber profili uygulandı", tw: "已套用桌面教學預設"),
                StudioPreset::DiscordClip => t!("Профиль: Клип Discord", "Preset: Discord Clip (auto-copy)", tr: "💬 Discord Klip profili uygulandı", tw: "已套用 Discord 片段預設"),
                StudioPreset::LaptopEco => t!("Профиль: Ноутбук / Эко (60 FPS)", "Preset: Laptop / Battery Eco (60 FPS)", tr: "💻 Laptop / Pil Tasarrufu profili uygulandı", tw: "已套用筆電省電預設"),
            };
            set_toast(s, lbl, true);
        }
        PickerResult::Window(i) if i < s.windows.len() => {
            s.selected_win = i;
            if allow_probe {
                restart_probe(s);
            }
            sync_preview_target(s);
        }
        PickerResult::Monitor(i) if i < s.monitors.len() => {
            s.cfg.monitor_idx = i;
            s.cfg.save();
            sync_preview_target(s);
        }
        PickerResult::AudioApp(i) if i <= s.windows.len() => {
            s.selected_audio_app = i;
            if allow_probe {
                restart_probe(s);
            }
        }
        PickerResult::OutputDev(i) if i <= s.outputs.len() => {
            s.cfg.output_device_id = if i == 0 {
                String::new()
            } else {
                s.outputs[i - 1].id.clone()
            };
            s.cfg.save();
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
            refresh_library(s);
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
        msg if msg == vsync::WM_APP_VSYNC && wp == STUDIO_VSYNC_SLOT as usize => {
            vsync::ack(STUDIO_VSYNC_SLOT);
            if !hw.is_null() && IsIconic(hw) != 0 {
                vsync::cancel(STUDIO_VSYNC_SLOT);
                return 0;
            }
            let still_moving = try_with_st_mut(|s| {
                let dt = vsync::frame_dt_secs(&mut s.springs.last_us);
                s.springs.step_all(dt)
            })
            .unwrap_or(false);
            if !still_moving {
                vsync::cancel(STUDIO_VSYNC_SLOT);
            }
            InvalidateRect(hw, null(), 0);
            return 0;
        }
        PREVIEW_READY_MSG | THUMB_READY_MSG => {
            if msg == THUMB_READY_MSG {
                try_with_st_mut(|s| {
                    for c in &mut s.clips {
                        if matches!(c.meta, ClipMetaState::Pending) {
                            c.meta = s.thumbs.get_or_request(&c.path, c.size_bytes, c.is_active_recording);
                        }
                    }
                });
            }
            if hw.is_null() || IsIconic(hw) == 0 {
                InvalidateRect(hw, null(), 0);
            }
            return 0;
        }
        STUDIO_CLIP_DONE_MSG => {
            let copied = wp != 0;
            let iconic = !hw.is_null() && IsIconic(hw) != 0;
            try_with_st_mut(|s| {
                refresh_library(s);
                if !iconic {
                    sync_preview_target(s);
                    restart_probe(s);
                }
                set_toast(
                    s,
                    if copied {
                        t!("✓ Сохранено и скопировано — Ctrl+V в Discord", "✓ Saved & copied — Ctrl+V in Discord", tr: "✓ Kayıt tamamlandı ve panoya kopyalandı (Ctrl+V)", tw: "✓ 已儲存並複製 — Ctrl+V 貼至 Discord")
                    } else {
                        t!("✓ Запись сохранена в «Клипы»", "✓ Recording saved to Clips", tr: "✓ Kayıt Kliplerim sekmesine eklendi", tw: "✓ 錄影已儲存至片段")
                    },
                    true,
                );
            });
            if !iconic {
                InvalidateRect(hw, null(), 0);
            }
            return 0;
        }
        WM_SIZE => {
            if wp == SIZE_MINIMIZED as usize {
                if !hw.is_null() && IsWindow(hw) != 0 {
                    KillTimer(hw, VU_TIMER);
                }
                vsync::cancel(STUDIO_VSYNC_SLOT);
                try_with_st_mut(|s| {
                    s.preview.update_target(PreviewTarget::default());
                    s.probe_stop.store(true, Relaxed);
                    let _ = s.live.begin_probe();
                });
            } else if wp == SIZE_RESTORED as usize || wp == SIZE_MAXIMIZED as usize {
                if !hw.is_null() && IsWindow(hw) != 0 {
                    SetTimer(hw, VU_TIMER, VU_TIMER_MS, None);
                }
                try_with_st_mut(|s| {
                    sync_preview_target(s);
                    if !super::running() {
                        restart_probe(s);
                    }
                });
                if !hw.is_null() && IsWindow(hw) != 0 {
                    InvalidateRect(hw, null(), 0);
                }
            }
            return 0;
        }
        WM_NCCALCSIZE if wp != 0 => return 0,
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            if !hw.is_null() && IsIconic(hw) != 0 {
                let mut ps: PAINTSTRUCT = zeroed();
                BeginPaint(hw, &mut ps);
                EndPaint(hw, &ps);
                return 0;
            }
            paint_studio(hw);
        }
        WM_DPICHANGED_MSG => {
            let new_dpi = (wp & 0xFFFF) as i32;
            if new_dpi >= 96 {
                let rc = &*(lp as *const RECT);
                let mon = MonitorFromWindow(hw, MONITOR_DEFAULTTONEAREST);
                let mut mi: MONITORINFO = zeroed();
                mi.cbSize = size_of::<MONITORINFO>() as u32;
                let eff_dpi = if GetMonitorInfoW(mon, &mut mi) != 0 {
                    effective_layout_dpi(new_dpi, mi.rcWork.right - mi.rcWork.left, mi.rcWork.bottom - mi.rcWork.top)
                } else {
                    new_dpi
                };
                try_with_st_mut(|s| {
                    s.dpi = eff_dpi;
                    s.res = None;
                });
                let w = px(W_LOGICAL, eff_dpi);
                let h = px(H_LOGICAL, eff_dpi);
                let cx = (rc.left + rc.right) / 2;
                let cy = (rc.top + rc.bottom) / 2;
                let (x, y) = if mi.rcWork.right > mi.rcWork.left && mi.rcWork.bottom > mi.rcWork.top {
                    (
                        (cx - w / 2).clamp(mi.rcWork.left, (mi.rcWork.right - w).max(mi.rcWork.left)),
                        (cy - h / 2).clamp(mi.rcWork.top, (mi.rcWork.bottom - h).max(mi.rcWork.top)),
                    )
                } else {
                    (rc.left, rc.top)
                };
                SetWindowPos(hw, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                InvalidateRect(hw, null(), 0);
            }
            return 0;
        }
        WM_TIMER if wp == VU_TIMER => {
            if !hw.is_null() && IsIconic(hw) != 0 {
                KillTimer(hw, VU_TIMER);
                return 0;
            }
            let dirty = try_with_st_mut(|s| {
                let t = now_ms();
                let toast_expired = s.toast.as_ref().is_some_and(|ts| t >= ts.until_ms);
                if toast_expired {
                    s.toast = None;
                }
                let mut bat_changed = false;
                if t.saturating_sub(s.bat_last_ms) >= 2500 {
                    s.bat_last_ms = t;
                    let next_bat = sys_power::battery_status();
                    if next_bat != s.bat {
                        s.bat = next_bat;
                        s.disk_last_ms = 0;
                        bat_changed = true;
                    }
                }
                let rec_on = super::running();
                let rec_paused = rec_on && super::active_is_paused();
                let secs = if rec_on { super::active_elapsed_secs() } else { 0 };
                let app_vu = s.live.app_peak_vu.load(Relaxed);
                let mic_vu = s.live.mic_peak_vu.load(Relaxed);
                let hold_anim = s.tab == StudioTab::Capture && (s.app_hold.is_animating(app_vu, t) || s.mic_hold.is_animating(mic_vu, t));
                let cur = (app_vu, mic_vu, rec_on, rec_paused, secs);
                vu_changed(&mut s.last_vu, cur) || hold_anim || toast_expired || bat_changed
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
            if y < px(60, dpi) && hit_test(x, y).is_none() {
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
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) as i16) as i32;
            let mut pt = POINT { x: (lp & 0xffff) as i16 as i32, y: ((lp >> 16) & 0xffff) as i16 as i32 };
            ScreenToClient(hw, &mut pt);
            let hov = hit_test(pt.x, pt.y).map(|x| x.1);
            let redrawn = try_with_st_mut(|s| {
                let steps = accumulate_wheel_steps(&mut s.wheel_accum, delta);
                if steps == 0 {
                    return false;
                }
                if s.tab == StudioTab::Library {
                    let max_sc = s.clips.len().saturating_sub(LIB_VISIBLE_CARDS) as i32;
                    let next = (s.scroll_idx as i32 - steps).clamp(0, max_sc) as usize;
                    if next != s.scroll_idx {
                        s.scroll_idx = next;
                        return true;
                    }
                    return false;
                }
                match hov {
                    Some(Hit::AppVolSlide) => {
                        let v = (s.cfg.app_volume_pct as i32 + steps * 5).clamp(0, 150) as u32;
                        s.cfg.app_volume_pct = v;
                        s.live.app_gain_pct.store(v, Relaxed);
                        s.cfg.save();
                        true
                    }
                    Some(Hit::MicVolSlide) => {
                        let v = (s.cfg.mic_volume_pct as i32 + steps * 5).clamp(0, 200) as u32;
                        s.cfg.mic_volume_pct = v;
                        s.live.mic_gain_pct.store(v, Relaxed);
                        s.cfg.save();
                        true
                    }
                    _ => false,
                }
            })
            .unwrap_or(false);
            if redrawn {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONDBLCLK | WM_RBUTTONUP => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            if let Some((_, hit @ (Hit::AppVolSlide | Hit::MicVolSlide))) = hit_test(x, y) {
                reset_slider(hit);
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
            let Some((rc, hit)) = hit_test(x, y) else {
                try_with_st_mut(|s| {
                    s.editing_clip = None;
                    s.rename_buf.clear();
                });
                InvalidateRect(hw, null(), 0);
                return 0;
            };
            let action = prepare_click_action(hw, rc, hit);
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
                StudioAction::PickPreset { rc } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_preset(hw, rc);
                        MODAL_OPEN.set(false);
                        if let Some(p) = picked {
                            apply_picker_result(hw, PickerResult::Preset(p), true);
                        }
                    }
                }
                StudioAction::PickWindow { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(hw, PickerResult::Window(i), true);
                        }
                    }
                }
                StudioAction::PickMonitor { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(hw, PickerResult::Monitor(i), true);
                        }
                    }
                }
                StudioAction::PickAudioApp { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(hw, PickerResult::AudioApp(i), true);
                        }
                    }
                }
                StudioAction::PickOutputDev { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(hw, PickerResult::OutputDev(i), true);
                        }
                    }
                }
                StudioAction::PickMic { rc, names, current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = popup_pick(hw, rc, &names, current);
                        MODAL_OPEN.set(false);
                        if let Some(i) = picked {
                            apply_picker_result(hw, PickerResult::Mic(i), true);
                        }
                    }
                }
                StudioAction::PickDir { current } => {
                    if !MODAL_OPEN.replace(true) {
                        let picked = pick_folder(hw, &current);
                        MODAL_OPEN.set(false);
                        if let Some(p) = picked {
                            apply_picker_result(hw, PickerResult::Dir(p), true);
                        }
                    }
                }
                StudioAction::OpenDir { path } => {
                    let _ = std::fs::create_dir_all(&path);
                    crate::open_path(&path);
                }
                StudioAction::PlayClip { path } => {
                    crate::open_path(&path);
                }
                StudioAction::CopyClip { path } => {
                    let ok = library::copy_file_to_clipboard(hw, &path);
                    try_with_st_mut(|s| {
                        set_toast(
                            s,
                            if ok {
                                t!("✓ Скопировано — вставьте в Discord (Ctrl+V)", "✓ Copied — paste in Discord with Ctrl+V!", tr: "✓ Panoya kopyalandı — Discord'a Ctrl+V yapıştır!", tw: "✓ 已複製 — 可直接 Ctrl+V 貼到 Discord！")
                            } else {
                                t!("Не удалось скопировать файл", "Failed to copy file to clipboard", tr: "Dosya panoya kopyalanamadı", tw: "無法複製檔案至剪貼簿")
                            },
                            ok,
                        );
                    });
                }
                StudioAction::RevealClip { path } => {
                    rustdows_common::reveal(&path.to_string_lossy());
                }
                StudioAction::RecycleClip { path } => {
                    if !MODAL_OPEN.replace(true) {
                        let ok = library::recycle_clip_pair(&path);
                        MODAL_OPEN.set(false);
                        try_with_st_mut(|s| {
                            s.thumbs.invalidate_path(&path);
                            refresh_library(s);
                            set_toast(
                                s,
                                if ok {
                                    t!("✓ Перемещено в Корзину", "✓ Moved to Recycle Bin", tr: "✓ Geri Dönüşüm Kutusuna taşındı", tw: "✓ 已移至資源回收筒")
                                } else {
                                    t!("Не удалось удалить файл", "Could not delete clip", tr: "Klip silinemedi", tw: "無法刪除片段")
                                },
                                ok,
                            );
                        });
                    }
                }
                StudioAction::PauseResume => {
                    super::toggle_pause_local();
                }
                StudioAction::StopRecording => {
                    super::stop_local();
                }
                StudioAction::StartRegion { cfg, audio_pid, keep_studio } => {
                    ShowWindow(hw, SW_HIDE);
                    stop_probe_and_wait();
                    super::region::start(cfg, audio_pid);
                    if !keep_studio {
                        DestroyWindow(hw);
                        return 0;
                    }
                }
                StudioAction::StartRecording { cfg, target_hwnd, audio_pid, rect, hmon, hz, keep_studio } => {
                    if keep_studio {
                        ShowWindow(hw, SW_MINIMIZE);
                        let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                        stop_probe_and_wait();
                        super::start_configured(cfg, target_hwnd, audio_pid, rect, hmon, hz);
                    } else {
                        ShowWindow(hw, SW_HIDE);
                        let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                        stop_probe_and_wait();
                        super::start_configured(cfg, target_hwnd, audio_pid, rect, hmon, hz);
                        DestroyWindow(hw);
                        return 0;
                    }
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
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp as u32) && handle_rename_char(ch) {
                InvalidateRect(hw, null(), 0);
                return 0;
            }
        }
        WM_KEYDOWN => {
            let vk = wp as u16;
            if handle_rename_key(vk) {
                InvalidateRect(hw, null(), 0);
                return 0;
            }
            match vk {
                VK_ESCAPE => {
                    DestroyWindow(hw);
                }
                VK_F1 | VK_F2 | VK_F3 => {
                    let tab = match vk {
                        VK_F1 => StudioTab::Capture,
                        VK_F2 => StudioTab::Library,
                        _ => StudioTab::Settings,
                    };
                    try_with_st_mut(|s| {
                        s.tab = tab;
                        if tab == StudioTab::Library {
                            refresh_library(s);
                        }
                        sync_preview_target(s);
                        trigger_anim(hw, s);
                    });
                    InvalidateRect(hw, null(), 0);
                }
                VK_SPACE => {
                    let rc = RECT::default();
                    let act = prepare_click_action(hw, rc, Hit::StartStop);
                    match act {
                        StudioAction::StopRecording => super::stop_local(),
                        StudioAction::StartRegion { cfg, audio_pid, keep_studio } => {
                            ShowWindow(hw, SW_HIDE);
                            stop_probe_and_wait();
                            super::region::start(cfg, audio_pid);
                            if !keep_studio {
                                DestroyWindow(hw);
                            }
                        }
                        StudioAction::StartRecording { cfg, target_hwnd, audio_pid, rect, hmon, hz, keep_studio } => {
                            if keep_studio {
                                ShowWindow(hw, SW_MINIMIZE);
                                let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                                stop_probe_and_wait();
                                super::start_configured(cfg, target_hwnd, audio_pid, rect, hmon, hz);
                            } else {
                                ShowWindow(hw, SW_HIDE);
                                let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                                stop_probe_and_wait();
                                super::start_configured(cfg, target_hwnd, audio_pid, rect, hmon, hz);
                                DestroyWindow(hw);
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        WM_DESTROY => {
            vsync::cancel(STUDIO_VSYNC_SLOT);
            try_with_st_mut(|s| {
                s.res = None;
                s.preview.update_target(PreviewTarget::default());
            });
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
        let cfg = RecorderConfig { fps: FpsChoice::Unlimited, mic_enabled: true, ..RecorderConfig::default() };
        let live = Arc::new(LiveAudioControls::from_cfg(&cfg));
        let springs = StudioSprings::from_cfg(&cfg);
        StudioState {
            hwnd: 0,
            dpi: 96,
            tab: StudioTab::Capture,
            cfg,
            monitors: vec![
                MonitorInfo { hmon: 1, label: "1 Ana Ekran (1920×1080)".into(), rect: (0, 0, 1920, 1080), hz: 180 },
                MonitorInfo { hmon: 2, label: "2 (2560×1440)".into(), rect: (1920, 0, 4480, 1440), hz: 144 },
            ],
            windows: vec![
                AppTarget { hwnd: 101, pid: 1001, title: "VALORANT".into(), exe: "valorant".into(), is_iconic: true, is_fullscreen_like: true },
                AppTarget { hwnd: 102, pid: 1002, title: "Discord".into(), exe: "discord".into(), is_iconic: false, is_fullscreen_like: false },
            ],
            outputs: vec![
                AudioDev { id: "out-1".into(), name: "Hoparlör (Realtek Audio)".into(), default: true },
                AudioDev { id: "out-2".into(), name: "Gaming Headset (USB)".into(), default: false },
            ],
            mics: vec![
                AudioDev { id: "mic-1".into(), name: "HyperX QuadCast".into(), default: true },
                AudioDev { id: "mic-2".into(), name: "Mic Two".into(), default: false },
            ],
            selected_win: 0,
            selected_audio_app: 0,
            live,
            probe_stop: Arc::new(AtomicBool::new(false)),
            probe_done: Arc::new(AtomicBool::new(true)),
            clips: Vec::new(),
            scroll_idx: 0,
            editing_clip: None,
            rename_buf: String::new(),
            disk_cache: Some((139 * 1024 * 1024 * 1024, 15000)),
            disk_last_ms: u64::MAX / 2,
            bat: BatteryStatus::default(),
            bat_last_ms: u64::MAX / 2,
            wheel_accum: 0,
            toast: None,
            app_hold: PeakHoldState::default(),
            mic_hold: PeakHoldState::default(),
            springs,
            hits: Vec::new(),
            hover: None,
            drag: 0,
            last_vu: (0, 0, false, false, 0),
            res: None,
            icons: IconCache::new(),
            preview: PreviewWorker::new(),
            thumbs: ThumbCache::new(0),
        }
    }

    #[test]
    fn modal_action_runs_without_holding_refcell_borrow() {
        ST.set(Some(test_state()));
        let rc = RECT { left: 10, top: 20, right: 200, bottom: 44 };
        assert!(matches!(unsafe { prepare_click_action(null_mut(), rc, Hit::Minimize) }, StudioAction::Minimize));
        assert!(matches!(unsafe { prepare_click_action(null_mut(), rc, Hit::WinPick) }, StudioAction::PickWindow { current: 0, .. }));
        assert!(matches!(unsafe { prepare_click_action(null_mut(), rc, Hit::PresetBtn) }, StudioAction::PickPreset { .. }));
        ST.with(|cell| {
            assert!(cell.try_borrow().is_ok());
            assert!(cell.try_borrow_mut().is_ok());
        });
        apply_picker_result(null_mut(), PickerResult::Window(1), false);
        assert_eq!(try_with_st(|s| s.selected_win), Some(1));
        apply_picker_result(null_mut(), PickerResult::Preset(StudioPreset::GamingUnlimited), false);
        assert_eq!(try_with_st(|s| s.cfg.fps), Some(FpsChoice::Unlimited));
        ST.set(None);
    }

    #[test]
    fn output_device_picker_updates_config_without_holding_borrow() {
        ST.set(Some(test_state()));
        let rc = RECT { left: 480, top: 137, right: 888, bottom: 163 };
        let act = unsafe { prepare_click_action(null_mut(), rc, Hit::OutputDevPick) };
        match act {
            StudioAction::PickOutputDev { names, current, .. } => {
                assert_eq!(current, 0);
                assert_eq!(names.len(), 3);
            }
            _ => panic!("expected PickOutputDev action"),
        }
        ST.with(|cell| {
            assert!(cell.try_borrow().is_ok());
            assert!(cell.try_borrow_mut().is_ok());
        });
        apply_picker_result(null_mut(), PickerResult::OutputDev(2), false);
        assert_eq!(try_with_st(|s| s.cfg.output_device_id.clone()).as_deref(), Some("out-2"));
        apply_picker_result(null_mut(), PickerResult::OutputDev(0), false);
        assert_eq!(try_with_st(|s| s.cfg.output_device_id.clone()).as_deref(), Some(""));
        ST.set(None);
    }

    #[test]
    fn tab_switching_slider_reset_and_inline_rename_keystrokes() {
        let mut st = test_state();
        st.cfg.app_volume_pct = 135;
        st.live.app_gain_pct.store(135, Relaxed);
        ST.set(Some(st));

        unsafe { prepare_click_action(null_mut(), RECT::default(), Hit::Tab(StudioTab::Settings)) };
        assert_eq!(try_with_st(|s| s.tab), Some(StudioTab::Settings));

        reset_slider(Hit::AppVolSlide);
        assert_eq!(try_with_st(|s| s.cfg.app_volume_pct), Some(100));

        // Inline rename keystrokes: type Turkish letters, backspace, then Escape cancels cleanly.
        try_with_st_mut(|s| {
            s.editing_clip = Some(0);
            s.rename_buf = "Klip".into();
        });
        assert!(handle_rename_char('ş'));
        assert!(handle_rename_char('!'));
        assert!(handle_rename_key(VK_BACK));
        assert_eq!(try_with_st(|s| s.rename_buf.clone()).as_deref(), Some("Klipş"));
        assert!(handle_rename_key(VK_ESCAPE));
        assert_eq!(try_with_st(|s| s.editing_clip), Some(None));
        ST.set(None);
    }

    #[test]
    fn vu_dirty_check_skips_redundant_repaints() {
        let mut last = (0u32, 0u32, false, false, 0u64);
        assert!(!vu_changed(&mut last, (0, 0, false, false, 0)));
        assert!(vu_changed(&mut last, (120, 0, false, false, 0)));
        assert!(!vu_changed(&mut last, (120, 0, false, false, 0)));
        assert!(vu_changed(&mut last, (120, 0, true, false, 1)));
    }

    #[test]
    fn laptop_effective_layout_dpi_prevents_bottom_transport_clipping_and_touchpad_accumulates() {
        // Desktop 1080p @ 100% keeps native 96 DPI (920 × 640).
        assert_eq!(effective_layout_dpi(96, 1920, 1032), 96);

        // Laptop 1366×768 @ 125% (120 DPI, work_h = 720): scales down proportionally so px(640, eff) <= 700.
        let eff_768 = effective_layout_dpi(120, 1366, 720);
        assert!((96..120).contains(&eff_768));
        assert!(px(W_LOGICAL, eff_768) <= 1366 - 16);
        assert!(px(H_LOGICAL, eff_768) <= 720 - 16);
        assert!(px(630, eff_768) < px(H_LOGICAL, eff_768), "Start Recording button (y=630) must never clip");

        // Laptop 1920×1080 @ 175% (168 DPI, work_h = 1008): fits cleanly inside 1008 px work height.
        let eff_175 = effective_layout_dpi(168, 1920, 1008);
        assert!((140..168).contains(&eff_175));
        assert!(px(W_LOGICAL, eff_175) <= 1920 - 24);
        assert!(px(H_LOGICAL, eff_175) <= 1008 - 24);

        // Precision laptop touchpad micro-deltas (8 × 15 = 120) emit exactly 1 step instead of 8!
        let mut acc = 0;
        let mut total_steps = 0;
        for _ in 0..7 {
            assert_eq!(accumulate_wheel_steps(&mut acc, 15), 0);
        }
        total_steps += accumulate_wheel_steps(&mut acc, 15);
        assert_eq!(total_steps, 1);
        assert_eq!(acc, 0);

        // Reversing finger direction resets residual accumulation immediately.
        assert_eq!(accumulate_wheel_steps(&mut acc, 90), 0);
        assert_eq!(accumulate_wheel_steps(&mut acc, -120), -1);

        // Standard desktop mouse wheel (120) remains 1:1.
        assert_eq!(accumulate_wheel_steps(&mut acc, 120), 1);
    }

    #[test]
    fn audio_target_pid_uses_system_fallback_on_monitor_auto_and_isolates_explicit_or_window() {
        let mut st = test_state();
        // Monitor mode + Auto (0) -> 0 (Full System audio, never random first Z-order window!)
        st.cfg.mode = CaptureMode::Monitor;
        st.selected_audio_app = 0;
        assert_eq!(audio_target_pid(&st), 0);

        // Monitor mode + explicit app selected (2 = Discord PID 1002) -> isolates PID 1002!
        st.selected_audio_app = 2;
        assert_eq!(audio_target_pid(&st), 1002);

        // Window mode + Auto (0) -> isolates the recorded window (selected_win 0 = VALORANT PID 1001)!
        st.cfg.mode = CaptureMode::Window;
        st.selected_win = 0;
        st.selected_audio_app = 0;
        assert_eq!(audio_target_pid(&st), 1001);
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

    #[test]
    fn minimized_studio_parks_preview_and_stops_vu_probe() {
        let mut st = test_state();
        st.hwnd = 0x1234;
        st.probe_stop.store(false, Relaxed);
        st.preview.update_target(PreviewTarget {
            active: true,
            mode: CaptureMode::Monitor,
            hwnd: 0,
            mon_rect: (0, 0, 1920, 1080),
            notify_hwnd: 0x1234,
        });
        assert!(st.preview.is_target_active());
        let gen_before = st.live.probe_gen.load(Relaxed);
        ST.set(Some(st));

        unsafe { studio_proc(null_mut(), WM_SIZE, SIZE_MINIMIZED as usize, 0) };

        let (stopped, gen_after, preview_active) = ST.with_borrow(|s| {
            let st = s.as_ref().unwrap();
            (st.probe_stop.load(Relaxed), st.live.probe_gen.load(Relaxed), st.preview.is_target_active())
        });
        assert!(stopped, "SIZE_MINIMIZED must stop the WASAPI VU probe immediately");
        assert!(gen_after > gen_before, "SIZE_MINIMIZED must bump probe generation");
        assert!(!preview_active, "SIZE_MINIMIZED must deactivate PreviewWorker target");

        let mut parked = false;
        for _ in 0..40 {
            if ST.with_borrow(|s| s.as_ref().unwrap().preview.is_parked()) {
                parked = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(parked, "PreviewWorker must park on Condvar after SIZE_MINIMIZED");

        // Restoring the window must reactivate live preview on Capture tab.
        unsafe { studio_proc(null_mut(), WM_SIZE, SIZE_RESTORED as usize, 0) };
        let restored_active = ST.with_borrow(|s| s.as_ref().unwrap().preview.is_target_active());
        assert!(restored_active, "SIZE_RESTORED must reactivate PreviewWorker on Capture tab");
        ST.with_borrow(|s| {
            let st = s.as_ref().unwrap();
            st.probe_stop.store(true, Relaxed);
            let _ = st.live.begin_probe();
            st.preview.update_target(PreviewTarget::default());
        });
        ST.set(None);
    }

    #[test]
    fn live_track_popup_menu_reentrancy_never_panics() {
        use windows_sys::Win32::{
            System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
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
            InvalidateRect(hw, null(), 0);
            UpdateWindow(hw);

            let win_rc = try_with_st(|s| s.hits.iter().copied().find(|(_, h)| *h == Hit::WinPick).map(|(r, _)| r)).flatten().expect("WinPick hitbox");
            let cx = (win_rc.left + win_rc.right) / 2;
            let cy = (win_rc.top + win_rc.bottom) / 2;
            let lparam = ((cy as u32 & 0xFFFF) << 16 | (cx as u32 & 0xFFFF)) as LPARAM;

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

            SendMessageW(hw, WM_LBUTTONDOWN, 0, lparam);
            blaster.join().expect("blaster thread");

            assert_ne!(IsWindow(hw), 0);
            assert!(!MODAL_OPEN.get());
            DestroyWindow(hw);
            ST.set(None);
            UnregisterClassW(cls.as_ptr(), hi);
            SetThreadDesktop(original);
            CloseDesktop(desk);
        });
        handle.join().expect("isolated desktop modal re-entrancy test panicked!");
    }

    #[test]
    #[ignore]
    fn render_studio_v093_tabs_screenshots() {
        use windows_sys::Win32::{
            Graphics::GdiPlus::{GdipCreateBitmapFromHBITMAP, GdipDisposeImage, GdipSaveImageToFile, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpImage},
            System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
            UI::Input::Ime::ImmDisableIME,
        };
        let out_dir = PathBuf::from(r"C:\Users\favdr\.gemini\antigravity\brain\8b1bc4ac-e26a-4af9-8193-2503f84d53a7");
        let handle = thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(-4isize as _);
            let original = GetThreadDesktop(GetCurrentThreadId());
            let dname = crate::wide(&format!("RustdowsStudioShot-{}", std::process::id()));
            let desk = CreateDesktopW(dname.as_ptr(), null(), null(), 0, DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS, null());
            assert!(!desk.is_null());
            assert_ne!(SetThreadDesktop(desk), 0);
            ImmDisableIME(GetCurrentThreadId());
            let _com = crate::ComGuard::sta();
            rustdows_common::style::load_private_fonts();
            let mut tok = 0usize;
            let mut inp: GdiplusStartupInput = zeroed();
            inp.GdiplusVersion = 1;
            GdiplusStartup(&mut tok, &inp, null_mut());

            let mut st = test_state();
            st.cfg.output_dir = PathBuf::from(r"C:\Users\favdr\Videos\Screen Recordings");
            st.cfg.mode = CaptureMode::Window;
            st.springs.mode.snap(mode_idx(CaptureMode::Window) as f32);
            st.live.app_peak_vu.store(480, Relaxed);
            st.live.mic_peak_vu.store(720, Relaxed);
            st.app_hold.update(640, now_ms());
            st.mic_hold.update(860, now_ms());
            st.clips = library::scan_recordings_dir(&st.cfg.output_dir, None);
            if st.clips.is_empty() {
                // Seed realistic mock clips so the visual check always verifies card thumbnails, badges & buttons.
                let make_thumb = |r0: u8, g0: u8, b0: u8, r1: u8, g1: u8, b1: u8| -> Vec<u8> {
                    let mut px = vec![0u8; THUMB_W * THUMB_H * 4];
                    for y in 0..THUMB_H {
                        for x in 0..THUMB_W {
                            let t = (x + y) as f32 / (THUMB_W + THUMB_H) as f32;
                            let i = (y * THUMB_W + x) * 4;
                            px[i] = (b0 as f32 + (b1 as f32 - b0 as f32) * t) as u8;
                            px[i + 1] = (g0 as f32 + (g1 as f32 - g0 as f32) * t) as u8;
                            px[i + 2] = (r0 as f32 + (r1 as f32 - r0 as f32) * t) as u8;
                            px[i + 3] = 255;
                        }
                    }
                    px
                };
                st.clips = vec![
                    ClipEntry {
                        path: PathBuf::from(r"C:\Users\favdr\Videos\Screen Recordings\VALORANT Clutch.mp4"),
                        stem: "VALORANT Clutch".into(),
                        size_bytes: 184 * 1024 * 1024,
                        modified_label: "28.12.2026  09:28".into(),
                        modified_sort: 3,
                        has_mic_wav: true,
                        is_active_recording: false,
                        meta: ClipMetaState::Ready(Arc::new(library::ClipMeta {
                            width: 1920,
                            height: 1080,
                            fps: 240,
                            duration_secs: 42,
                            codec_label: "HEVC",
                            thumb_bgra: make_thumb(22, 34, 68, 224, 68, 86),
                        })),
                    },
                    ClipEntry {
                        path: PathBuf::from(r"C:\Users\favdr\Videos\Screen Recordings\Desktop Demo.mp4"),
                        stem: "Desktop Demo".into(),
                        size_bytes: 52 * 1024 * 1024,
                        modified_label: "28.12.2026  09:15".into(),
                        modified_sort: 2,
                        has_mic_wav: false,
                        is_active_recording: false,
                        meta: ClipMetaState::Ready(Arc::new(library::ClipMeta {
                            width: 1920,
                            height: 1080,
                            fps: 60,
                            duration_secs: 18,
                            codec_label: "HEVC",
                            thumb_bgra: make_thumb(18, 62, 118, 46, 178, 128),
                        })),
                    },
                    ClipEntry {
                        path: PathBuf::from(r"C:\Users\favdr\Videos\Screen Recordings\Discord Clip.mp4"),
                        stem: "Discord Clip".into(),
                        size_bytes: 19 * 1024 * 1024,
                        modified_label: "28.12.2026  08:50".into(),
                        modified_sort: 1,
                        has_mic_wav: false,
                        is_active_recording: false,
                        meta: ClipMetaState::Ready(Arc::new(library::ClipMeta {
                            width: 1920,
                            height: 1080,
                            fps: 60,
                            duration_secs: 12,
                            codec_label: "H.264",
                            thumb_bgra: make_thumb(48, 32, 92, 128, 76, 220),
                        })),
                    },
                ];
            } else {
                for c in st.clips.iter_mut().take(4) {
                    if let Ok(m) = library::probe_clip_fast(&c.path) {
                        c.meta = ClipMetaState::Ready(Arc::new(m));
                    }
                }
            }
            ST.set(Some(st));

            let hi = GetModuleHandleW(null());
            let cls = crate::wide("RustdowsRecStudioShot");
            let mut wc: WNDCLASSW = zeroed();
            wc.hInstance = hi;
            wc.lpfnWndProc = Some(studio_proc);
            wc.lpszClassName = cls.as_ptr();
            RegisterClassW(&wc);
            let hw = CreateWindowExW(WS_EX_TOOLWINDOW, cls.as_ptr(), null(), WS_POPUP | WS_VISIBLE, 0, 0, W_LOGICAL, H_LOGICAL, null_mut(), null_mut(), hi, null());
            assert!(!hw.is_null());

            // PNG encoder CLSID: {557CF406-1A04-11D3-9A73-0000F81EF32E}
            let png_clsid = windows_sys::core::GUID {
                data1: 0x557CF406,
                data2: 0x1A04,
                data3: 0x11D3,
                data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
            };

            for (tab, fname) in [
                (StudioTab::Capture, "studio_v093_tab1_capture.png"),
                (StudioTab::Library, "studio_v093_tab2_library.png"),
                (StudioTab::Settings, "studio_v093_tab3_settings.png"),
            ] {
                try_with_st_mut(|s| {
                    s.tab = tab;
                    s.springs.tab.snap(tab.index() as f32);
                });
                InvalidateRect(hw, null(), 0);
                UpdateWindow(hw);
                let out_path = out_dir.join(fname);
                let saved = try_with_st(|s| {
                    let Some(r) = s.res.as_ref() else { return false };
                    let mut gp: *mut GpBitmap = null_mut();
                    if GdipCreateBitmapFromHBITMAP(r.bmp, null_mut(), &mut gp) != 0 || gp.is_null() {
                        return false;
                    }
                    let ok = GdipSaveImageToFile(gp as *mut GpImage, crate::wide(&out_path.to_string_lossy()).as_ptr(), &png_clsid, null()) == 0;
                    GdipDisposeImage(gp as *mut GpImage);
                    ok
                })
                .unwrap_or(false);
                assert!(saved, "Failed saving {fname}");
            }

            DestroyWindow(hw);
            ST.set(None);
            UnregisterClassW(cls.as_ptr(), hi);
            SetThreadDesktop(original);
            CloseDesktop(desk);
        });
        handle.join().expect("screenshot render panicked");
    }
}
