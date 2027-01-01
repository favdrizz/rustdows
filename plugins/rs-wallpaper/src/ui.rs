//! Standalone FrameRust animated wallpaper gallery UI (`rs-wallpaper.exe --ui`).
//! Single-instance (`Local\RustdowsWallpaperUI`), Per-Monitor DPI v2, dark Fluent/Oxid aesthetic with live
//! animated miniature previews of all 6 built-in scenes, static OS theme chips, and custom video picker.
use std::{cell::RefCell, mem::size_of, path::{Path, PathBuf}, ptr::{null, null_mut}, result::Result::Ok};
use rustdows_common::{
    frame_catalog,
    launch::executable_args,
    live_wallpaper::{self, Live, PLAYER_CTL_CLASS, wallpaper_engine_running},
    startup::RUN_KEY,
    style,
    t,
    wallpaper,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
        Gdi::*,
        GdiPlus::*,
    },
    System::{
        Com::CoTaskMemFree,
        LibraryLoader::GetModuleHandleW,
        Registry::{HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW},
        Threading::CreateMutexW,
    },
    UI::{
        Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW},
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext},
        Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
        Shell::{FOLDERID_Videos, SHGetKnownFolderPath},
        WindowsAndMessaging::*,
    },
};
use crate::scenes::{self, SceneState};

const WIN_CLASS: &str = "RustdowsWallpaperGallery";
const RUN_NAME: &str = "RustdowsWallpaper";
const BASE_W: i32 = 880;
const BASE_H: i32 = 580;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_ANIM: usize = 10;
const ANIM_MS: u32 = 33;
const SPEEDS: [u32; 6] = [50, 75, 100, 125, 150, 200];
const VIDEO_EXTS: [&str; 4] = ["mp4", "m4v", "mov", "wmv"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Box4 {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Box4 {
    fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    fn right(self) -> i32 {
        self.x + self.w
    }
    fn bottom(self) -> i32 {
        self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Speed,
    Pause,
    AddVideo,
    TurnOff,
    Scene(usize),
    Static(usize),
    Video(usize),
}

struct GalleryLayout {
    header_btns: [Box4; 4], // speed, pause, add, off
    cards: [Box4; 6],
    statics: [Box4; 2],
    videos: Vec<Box4>,
}

fn s(v: i32, dpi: f32) -> i32 {
    ((v as f32) * dpi).round() as i32
}

fn build_layout(w: i32, h: i32, dpi: f32, video_count: usize) -> GalleryLayout {
    let pad = s(22, dpi);
    let bh = s(32, dpi);
    let by = s(18, dpi);
    let gap = s(8, dpi);
    let mut rx = w - pad;
    let mut btns = [Box4 { x: 0, y: 0, w: 0, h: 0 }; 4];
    let widths = [s(110, dpi), s(138, dpi), s(106, dpi), s(96, dpi)]; // TurnOff, AddVideo, Pause, Speed (right to left)
    for (idx, bw) in widths.into_iter().enumerate() {
        rx -= bw;
        btns[3 - idx] = Box4 { x: rx, y: by, w: bw, h: bh };
        rx -= gap;
    }

    let grid_top = s(92, dpi);
    let grid_bottom = h - s(112, dpi);
    let cgap_x = s(16, dpi);
    let cgap_y = s(16, dpi);
    let cols = 3;
    let rows = 2;
    let cw = ((w - pad * 2 - cgap_x * (cols - 1)) / cols).max(s(120, dpi));
    let ch = ((grid_bottom - grid_top - cgap_y * (rows - 1)) / rows).max(s(90, dpi));
    let mut cards = [Box4 { x: 0, y: 0, w: 0, h: 0 }; 6];
    for i in 0..6 {
        let r = (i / cols as usize) as i32;
        let c = (i % cols as usize) as i32;
        cards[i] = Box4 { x: pad + c * (cw + cgap_x), y: grid_top + r * (ch + cgap_y), w: cw, h: ch };
    }

    let strip_y = h - s(76, dpi);
    let chip_h = s(34, dpi);
    let chip_gap = s(10, dpi);
    let mut sx = pad;
    let sw1 = s(172, dpi);
    let sw2 = s(172, dpi);
    let statics = [
        Box4 { x: sx, y: strip_y, w: sw1, h: chip_h },
        Box4 { x: sx + sw1 + chip_gap, y: strip_y, w: sw2, h: chip_h },
    ];
    sx += sw1 + sw2 + chip_gap * 2;
    let mut videos = Vec::new();
    let max_v = video_count.min(4);
    let vw = s(118, dpi);
    for _ in 0..max_v {
        if sx + vw > w - pad {
            break;
        }
        videos.push(Box4 { x: sx, y: strip_y, w: vw, h: chip_h });
        sx += vw + chip_gap;
    }

    GalleryLayout { header_btns: btns, cards, statics, videos }
}

fn hit_test(layout: &GalleryLayout, px: i32, py: i32) -> Option<Hit> {
    if layout.header_btns[0].contains(px, py) { return Some(Hit::Speed); }
    if layout.header_btns[1].contains(px, py) { return Some(Hit::Pause); }
    if layout.header_btns[2].contains(px, py) { return Some(Hit::AddVideo); }
    if layout.header_btns[3].contains(px, py) { return Some(Hit::TurnOff); }
    for (i, &c) in layout.cards.iter().enumerate() {
        if c.contains(px, py) { return Some(Hit::Scene(i)); }
    }
    for (i, &b) in layout.statics.iter().enumerate() {
        if b.contains(px, py) { return Some(Hit::Static(i)); }
    }
    for (i, &b) in layout.videos.iter().enumerate() {
        if b.contains(px, py) { return Some(Hit::Video(i)); }
    }
    None
}

fn wide(st: &str) -> Vec<u16> {
    st.encode_utf16().chain([0]).collect()
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

fn set_run_key(value: &str) {
    unsafe {
        let mut hkey: HKEY = null_mut();
        let sub = wide(RUN_KEY);
        if RegCreateKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, null(), 0, KEY_SET_VALUE, null(), &mut hkey, null_mut()) != 0 {
            return;
        }
        let name = wide(RUN_NAME);
        if value.is_empty() {
            RegDeleteValueW(hkey, name.as_ptr());
        } else {
            let data = wide(value);
            RegSetValueExW(hkey, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32);
        }
        RegCloseKey(hkey);
    }
}

fn ensure_player_running() {
    let cls = wide(PLAYER_CTL_CLASS);
    let existing = unsafe { FindWindowExW(HWND_MESSAGE, null_mut(), cls.as_ptr(), null()) };
    if existing.is_null() {
        if let Ok(me) = std::env::current_exe() {
            let _ = executable_args(&me, &["--player"]);
        }
    } else {
        live_wallpaper::notify_player_reload();
    }
}

fn own_videos_dir() -> Option<PathBuf> {
    unsafe {
        let mut p: *mut u16 = null_mut();
        if SHGetKnownFolderPath(&FOLDERID_Videos, 0, null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let dir = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        CoTaskMemFree(p.cast());
        Some(PathBuf::from(dir).join("Rustdows Wallpapers"))
    }
}

fn list_own_videos() -> Vec<(String, PathBuf)> {
    let Some(dir) = own_videos_dir() else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| VIDEO_EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)))
        })
        .map(|p| (p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), p))
        .collect();
    out.sort_by_key(|(title, _)| title.to_lowercase());
    out
}

fn copy_video_to_library(src: &Path) -> Result<PathBuf, String> {
    let dir = own_videos_dir().ok_or_else(|| "Videos".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    let ext = src.extension().unwrap_or_default().to_string_lossy();
    let mut n = 1usize;
    loop {
        let dst = dir.join(if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") });
        if !dst.exists() {
            std::fs::copy(src, &dst).map_err(|e| e.to_string())?;
            return Ok(dst);
        }
        if std::fs::read(&dst).ok() == std::fs::read(src).ok() {
            return Ok(dst);
        }
        n += 1;
    }
}

fn pick_video_file(owner: HWND) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    let filter: Vec<u16> = "Video (*.mp4;*.m4v;*.mov;*.wmv)\0*.mp4;*.m4v;*.mov;*.wmv\0\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if unsafe { GetOpenFileNameW(&mut ofn) } != 0 {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
    } else {
        None
    }
}

struct UiState {
    scenes: Vec<(&'static frame_catalog::DefaultWallpaperSpec, SceneState)>,
    statics: Vec<&'static frame_catalog::DefaultWallpaperSpec>,
    videos: Vec<(String, PathBuf)>,
    live: Live,
    hover: Option<Hit>,
    status: String,
    we_running: bool,
    tracking: bool,
}

impl UiState {
    fn new() -> Self {
        let scenes = frame_catalog::live_specs()
            .map(|spec| (spec, SceneState::new(spec.id, 672, 378)))
            .collect();
        let statics = frame_catalog::ALL_SPECS.iter().filter(|sp| !sp.is_live).collect();
        Self {
            scenes,
            statics,
            videos: list_own_videos(),
            live: Live::load(),
            hover: None,
            status: String::new(),
            we_running: wallpaper_engine_running(),
            tracking: false,
        }
    }

    fn activate_live(&mut self, value: &str, label: &str) {
        self.we_running = wallpaper_engine_running();
        if self.we_running {
            self.status = t!(
                "Wallpaper Engine сейчас работает — сначала закройте его.",
                "Wallpaper Engine is running — close it first.",
                tr: "Wallpaper Engine çalışıyor — önce kapatın.",
                tw: "Wallpaper Engine 正在執行 — 請先關閉。"
            )
            .into();
            return;
        }
        // Explicitly selecting a Rustdows scene/video hands control back from external frame-rust.
        if !rustdows_common::proc::pids("frame-tools.exe").is_empty()
            || !rustdows_common::proc::pids("frame-rust.exe").is_empty()
        {
            if let (Some(fr), Some(ad)) = (
                frame_catalog::find_frame_rust_exe_for_user(None),
                std::env::var_os("APPDATA").map(PathBuf::from),
            ) {
                frame_catalog::deactivate_frame_rust(&fr, &ad);
            }
        }
        self.live.set_video(None, value);
        match self.live.save() {
            Ok(()) => {
                if let Ok(me) = std::env::current_exe() {
                    set_run_key(&format!("\"{}\" --player", me.display()));
                }
                ensure_player_running();
                self.status = format!("{} · {label}", t!("Активно", "Active", tr: "Etkin", tw: "已啟用"));
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    fn turn_off(&mut self) {
        live_wallpaper::off();
        set_run_key("");
        self.live = Live::load();
        self.status = t!(
            "Живые обои выключены",
            "Live wallpaper turned off",
            tr: "Canlı duvar kâğıdı kapatıldı",
            tw: "已關閉動態桌布"
        )
        .into();
    }

    fn apply_static(&mut self, spec: &'static frame_catalog::DefaultWallpaperSpec) {
        self.we_running = wallpaper_engine_running();
        if self.we_running {
            self.status = t!(
                "Wallpaper Engine сейчас работает — сначала закройте его.",
                "Wallpaper Engine is running — close it first.",
                tr: "Wallpaper Engine çalışıyor — önce kapatın.",
                tw: "Wallpaper Engine 正在執行 — 請先關閉。"
            )
            .into();
            return;
        }
        live_wallpaper::off();
        set_run_key("");
        self.live = Live::load();
        match frame_catalog::ensure_static_bmp(spec.id, 1920, 1080) {
            Ok(bmp) if wallpaper::set(&bmp.to_string_lossy()) => {
                self.status = format!(
                    "{} · {}",
                    t!("Применено", "Applied", tr: "Uygulandı", tw: "已套用"),
                    frame_catalog::localized_title(spec)
                );
            }
            Ok(_) => self.status = t!("Не удалось применить фон", "Could not apply wallpaper", tr: "Duvar kâğıdı uygulanamadı", tw: "無法套用桌布").into(),
            Err(e) => self.status = e,
        }
    }

    fn handle_click(&mut self, hwnd: HWND, hit: Hit) {
        match hit {
            Hit::Speed => {
                let next = SPEEDS.iter().copied().find(|&sp| sp > self.live.speed).unwrap_or(SPEEDS[0]);
                self.live.speed = next;
                let _ = self.live.save();
                for (_, st) in &mut self.scenes {
                    st.set_speed_pct(next);
                }
            }
            Hit::Pause => {
                self.live.pause = !self.live.pause;
                let _ = self.live.save();
            }
            Hit::AddVideo => {
                if let Some(src) = pick_video_file(hwnd) {
                    match copy_video_to_library(&src) {
                        Ok(dst) => {
                            let label = dst.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                            self.videos = list_own_videos();
                            self.activate_live(&dst.to_string_lossy(), &label);
                        }
                        Err(e) => self.status = e,
                    }
                }
            }
            Hit::TurnOff => self.turn_off(),
            Hit::Scene(i) => {
                if let Some((spec, _)) = self.scenes.get(i) {
                    let target = format!("catalog:{}", spec.id);
                    let title = frame_catalog::localized_title(spec);
                    self.activate_live(&target, title);
                }
            }
            Hit::Static(i) => {
                if let Some(&spec) = self.statics.get(i) {
                    self.apply_static(spec);
                }
            }
            Hit::Video(i) => {
                if let Some((title, path)) = self.videos.get(i).cloned() {
                    self.activate_live(&path.to_string_lossy(), &title);
                }
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

unsafe fn add_round_path(path: *mut GpPath, b: Box4, rad: f32) {
    let (x, y, w, h) = (b.x as f32, b.y as f32, b.w as f32, b.h as f32);
    let d = (rad * 2.0).min(w).min(h).max(1.0);
    unsafe {
        GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
    }
}

unsafe fn fill_round(g: *mut GpGraphics, b: Box4, rad: f32, fill: u32, stroke: Option<(u32, f32)>) {
    unsafe {
        let mut path: *mut GpPath = null_mut();
        GdipCreatePath(FillModeAlternate, &mut path);
        add_round_path(path, b, rad);
        let mut br: *mut GpSolidFill = null_mut();
        GdipCreateSolidFill(fill, &mut br);
        GdipFillPath(g, br.cast(), path);
        GdipDeleteBrush(br.cast());
        if let Some((col, width)) = stroke {
            let mut pen: *mut GpPen = null_mut();
            GdipCreatePen1(col, width, UnitPixel, &mut pen);
            GdipDrawPath(g, pen, path);
            GdipDeletePen(pen);
        }
        GdipDeletePath(path);
    }
}

unsafe fn draw_text(dc: HDC, text: &str, r: Box4, px_h: i32, weight: i32, col: u32, flags: u32) {
    unsafe {
        let face = wide(style::sans_face());
        let font = CreateFontW(-px_h.max(10), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        let old = SelectObject(dc, font.cast());
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, col);
        let mut rc = RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() };
        let w = wide(text);
        DrawTextW(dc, w.as_ptr(), -1, &mut rc, flags | DT_NOPREFIX);
        SelectObject(dc, old);
        DeleteObject(font.cast());
    }
}

unsafe fn paint_ui(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let (cw, ch) = (rc.right.max(1), rc.bottom.max(1));
        let dpi = (GetDpiForWindow(hwnd) as f32 / 96.0).max(0.75);

        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, cw, ch);
        let old_bmp = SelectObject(mem, bmp.cast());
        let bg = CreateSolidBrush(rgb(14, 16, 22));
        FillRect(mem, &rc, bg);
        DeleteObject(bg.cast());

        let mut g: *mut GpGraphics = null_mut();
        GdipCreateFromHDC(mem, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);

        STATE.with(|cell| {
            let Ok(st) = cell.try_borrow() else { return };
            let Some(st) = st.as_ref() else { return };
            let layout = build_layout(cw, ch, dpi, st.videos.len());
            let pad = s(22, dpi);

            // Title & subtitle
            draw_text(mem, "FrameRust", Box4 { x: pad, y: s(12, dpi), w: s(200, dpi), h: s(28, dpi) }, s(22, dpi), 700, rgb(244, 247, 252), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(
                mem,
                t!("Встроенные живые обои Rustdows", "Built-in live wallpapers · Rustdows", tr: "Yerleşik canlı duvar kâğıtları · Rustdows", tw: "Rustdows 內建動態桌布"),
                Box4 { x: pad, y: s(38, dpi), w: s(320, dpi), h: s(18, dpi) },
                s(12, dpi),
                400,
                rgb(154, 164, 182),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            // Header control pills
            let btn_labels = [
                format!("{}: {}%", t!("Скорость", "Speed", tr: "Hız", tw: "速度"), st.live.speed),
                format!(
                    "{}: {}",
                    t!("Пауза", "Game pause", tr: "Oyun duraklat", tw: "遊戲暫停"),
                    if st.live.pause { t!("Вкл", "On", tr: "Açık", tw: "開") } else { t!("Выкл", "Off", tr: "Kapalı", tw: "關") }
                ),
                t!("Добавить…", "Add video…", tr: "Video Ekle…", tw: "新增影片…").to_string(),
                t!("Выключить", "Turn off", tr: "Canlıyı Kapat", tw: "關閉動態").to_string(),
            ];
            let btn_hits = [Hit::Speed, Hit::Pause, Hit::AddVideo, Hit::TurnOff];
            for i in 0..4 {
                let hot = st.hover == Some(btn_hits[i]);
                let fill = if i == 3 && hot { argb(255, 76, 30, 38) } else if hot { argb(255, 42, 48, 64) } else { argb(255, 25, 29, 40) };
                let stroke = if hot { argb(220, 56, 189, 248) } else { argb(44, 255, 255, 255) };
                fill_round(g, layout.header_btns[i], s(9, dpi) as f32, fill, Some((stroke, 1.0)));
                draw_text(mem, &btn_labels[i], layout.header_btns[i], s(12, dpi), 500, rgb(236, 241, 248), DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }

            // Optional Wallpaper Engine safety banner
            if st.we_running {
                let banner = Box4 { x: pad, y: s(62, dpi), w: cw - pad * 2, h: s(22, dpi) };
                fill_round(g, banner, s(6, dpi) as f32, argb(72, 245, 158, 11), Some((argb(140, 245, 158, 11), 1.0)));
                draw_text(
                    mem,
                    t!(
                        "Wallpaper Engine работает — Rustdows не вмешивается в ваш текущий фон.",
                        "Wallpaper Engine is running — Rustdows will not overwrite your active wallpaper.",
                        tr: "Wallpaper Engine çalışıyor — mevcut duvar kâğıdınıza müdahale edilmiyor.",
                        tw: "Wallpaper Engine 正在執行 — Rustdows 不會覆寫您目前的桌布。"
                    ),
                    banner,
                    s(11, dpi),
                    500,
                    rgb(253, 224, 140),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }

            // 3x2 live animated scene cards
            for (i, (spec, scene)) in st.scenes.iter().enumerate() {
                let card = layout.cards[i];
                let active = st.live.video.eq_ignore_ascii_case(&format!("catalog:{}", spec.id));
                let hot = st.hover == Some(Hit::Scene(i));
                let border = if active {
                    argb(245, 52, 211, 153)
                } else if hot {
                    argb(235, 56, 189, 248)
                } else {
                    argb(38, 255, 255, 255)
                };
                let fill = if hot { argb(255, 30, 35, 48) } else { argb(255, 22, 25, 34) };
                fill_round(g, card, s(12, dpi) as f32, fill, Some((border, if active { 2.0 } else { 1.0 })));

                // Live animated miniature preview
                let inset = s(7, dpi);
                let title_h = s(30, dpi);
                let prev = Box4 { x: card.x + inset, y: card.y + inset, w: card.w - inset * 2, h: card.h - inset - title_h };
                let rgn = CreateRoundRectRgn(prev.x, prev.y, prev.right() + 1, prev.bottom() + 1, s(8, dpi), s(8, dpi));
                SaveDC(mem);
                SelectClipRgn(mem, rgn);
                SetViewportOrgEx(mem, prev.x, prev.y, null_mut());
                scene.paint(mem, prev.w, prev.h);
                SetViewportOrgEx(mem, 0, 0, null_mut());
                RestoreDC(mem, -1);
                DeleteObject(rgn.cast());

                if active {
                    let badge = Box4 { x: prev.right() - s(62, dpi), y: prev.y + s(7, dpi), w: s(55, dpi), h: s(20, dpi) };
                    fill_round(g, badge, s(10, dpi) as f32, argb(235, 16, 185, 129), None);
                    draw_text(mem, t!("Активно", "Active", tr: "Etkin", tw: "已啟用"), badge, s(11, dpi), 600, rgb(10, 22, 18), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }

                let tr = Box4 { x: card.x + s(12, dpi), y: card.bottom() - title_h, w: card.w - s(24, dpi), h: title_h };
                draw_text(mem, frame_catalog::localized_title(spec), tr, s(13, dpi), 600, rgb(238, 242, 248), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }

            // Bottom strip header + static OS themes + custom videos
            draw_text(
                mem,
                t!("Статические темы и ваши видео", "Static themes & your videos", tr: "Statik Temalar ve Videolarınız", tw: "靜態主題與您的影片"),
                Box4 { x: pad, y: ch - s(99, dpi), w: cw - pad * 2, h: s(18, dpi) },
                s(12, dpi),
                600,
                rgb(154, 164, 182),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            for (i, &spec) in st.statics.iter().enumerate() {
                let b = layout.statics[i];
                let hot = st.hover == Some(Hit::Static(i));
                fill_round(g, b, s(9, dpi) as f32, if hot { argb(255, 36, 42, 58) } else { argb(255, 24, 28, 38) }, Some((if hot { argb(220, 56, 189, 248) } else { argb(36, 255, 255, 255) }, 1.0)));
                draw_text(mem, frame_catalog::localized_title(spec), Box4 { x: b.x + s(10, dpi), y: b.y, w: b.w - s(20, dpi), h: b.h }, s(11, dpi), 500, rgb(230, 236, 245), DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            for (i, &b) in layout.videos.iter().enumerate() {
                let (title, path) = &st.videos[i];
                let active = st.live.video.eq_ignore_ascii_case(&path.to_string_lossy());
                let hot = st.hover == Some(Hit::Video(i));
                let stroke = if active { argb(240, 52, 211, 153) } else if hot { argb(220, 56, 189, 248) } else { argb(36, 255, 255, 255) };
                fill_round(g, b, s(9, dpi) as f32, if hot { argb(255, 36, 42, 58) } else { argb(255, 24, 28, 38) }, Some((stroke, 1.0)));
                draw_text(mem, title, Box4 { x: b.x + s(8, dpi), y: b.y, w: b.w - s(16, dpi), h: b.h }, s(11, dpi), 500, rgb(225, 232, 244), DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }

            // Status bar
            if !st.status.is_empty() {
                draw_text(
                    mem,
                    &st.status,
                    Box4 { x: pad, y: ch - s(30, dpi), w: cw - pad * 2, h: s(20, dpi) },
                    s(11, dpi),
                    400,
                    rgb(125, 211, 252),
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }
        });

        GdipDeleteGraphics(g);
        BitBlt(hdc, 0, 0, cw, ch, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp.cast());
        DeleteDC(mem);
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn ui_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe { paint_ui(hwnd) };
            0
        }
        WM_TIMER if wp == TIMER_ANIM => {
            STATE.with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    if let Some(st) = slot.as_mut() {
                        for (_, scene) in &mut st.scenes {
                            scene.step_dt(0.033);
                        }
                    }
                }
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_MOUSEMOVE => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mut rc: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut rc) };
            let dpi = (unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0).max(0.75);
            let changed = STATE.with(|cell| {
                let mut slot = cell.borrow_mut();
                let Some(st) = slot.as_mut() else { return false };
                if !st.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe { TrackMouseEvent(&mut tme) };
                    st.tracking = true;
                }
                let layout = build_layout(rc.right, rc.bottom, dpi, st.videos.len());
                let next = hit_test(&layout, x, y);
                let diff = next != st.hover;
                st.hover = next;
                diff
            });
            if changed {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_MOUSELEAVE => {
            STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.tracking = false;
                    st.hover = None;
                }
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mut rc: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut rc) };
            let dpi = (unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0).max(0.75);
            STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    let layout = build_layout(rc.right, rc.bottom, dpi, st.videos.len());
                    if let Some(hit) = hit_test(&layout, x, y) {
                        st.handle_click(hwnd, hit);
                    }
                }
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_SIZE => {
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_DESTROY => {
            unsafe {
                KillTimer(hwnd, TIMER_ANIM);
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

pub fn run_ui() -> windows_core::Result<()> {
    if (unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } != 0)
        && !std::env::args().any(|a| a.eq_ignore_ascii_case("--unelevated"))
    {
        if let Ok(me) = std::env::current_exe()
            && executable_args(&me, &["--ui", "--unelevated"])
        {
            return Ok(());
        }
    }
    unsafe {
        let mutex_name = wide(r"Local\RustdowsWallpaperUI");
        CreateMutexW(null(), 0, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let cls = wide(WIN_CLASS);
            let existing = FindWindowW(cls.as_ptr(), null());
            if !existing.is_null() {
                ShowWindow(existing, SW_RESTORE);
                SetForegroundWindow(existing);
            }
            return Ok(());
        }

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut gdip_token = 0usize;
        let gdip_in = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
        GdiplusStartup(&mut gdip_token, &gdip_in, null_mut());

        // Ensure scenes module stays imported cleanly even if only UI runs
        let _ = scenes::parse_scene_id("catalog:aurora-borealis");

        STATE.with(|cell| *cell.borrow_mut() = Some(UiState::new()));
        let hinst = GetModuleHandleW(null());
        let cls = wide(WIN_CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(ui_wnd_proc),
            hInstance: hinst,
            lpszClassName: cls.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetStockObject(BLACK_BRUSH).cast(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let dpi_sys = {
            let dc = GetDC(null_mut());
            let v = (GetDeviceCaps(dc, LOGPIXELSX as i32) as f32 / 96.0).max(1.0);
            ReleaseDC(null_mut(), dc);
            v
        };
        let mut wr = RECT { left: 0, top: 0, right: s(BASE_W, dpi_sys), bottom: s(BASE_H, dpi_sys) };
        let style_flags = WS_OVERLAPPEDWINDOW & !WS_MAXIMIZEBOX;
        AdjustWindowRect(&mut wr, style_flags, 0);
        let title = wide("Rustdows FrameRust");
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            style_flags | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            wr.right - wr.left,
            wr.bottom - wr.top,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if !hwnd.is_null() {
            let dark: i32 = 1;
            DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&dark as *const i32).cast(), 4);
            SetTimer(hwnd, TIMER_ANIM, ANIM_MS, None);
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
            let mut m: MSG = std::mem::zeroed();
            while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        STATE.with(|cell| *cell.borrow_mut() = None);
        if gdip_token != 0 {
            GdiplusShutdown(gdip_token);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_card_layout_and_hit_test() {
        let layout = build_layout(880, 580, 1.0, 2);
        assert_eq!(layout.cards.len(), 6);
        assert_eq!(layout.videos.len(), 2);
        for (i, card) in layout.cards.iter().enumerate() {
            assert_eq!(hit_test(&layout, card.x + card.w / 2, card.y + card.h / 2), Some(Hit::Scene(i)));
            assert!(card.right() <= 880 && card.bottom() <= 580);
        }
        assert_eq!(hit_test(&layout, layout.header_btns[0].x + 5, layout.header_btns[0].y + 5), Some(Hit::Speed));
        assert_eq!(hit_test(&layout, layout.header_btns[3].x + 5, layout.header_btns[3].y + 5), Some(Hit::TurnOff));
        assert_eq!(hit_test(&layout, layout.statics[0].x + 5, layout.statics[0].y + 5), Some(Hit::Static(0)));
        assert_eq!(hit_test(&layout, layout.videos[1].x + 5, layout.videos[1].y + 5), Some(Hit::Video(1)));
        assert_eq!(hit_test(&layout, 1, 1), None);
    }
}
