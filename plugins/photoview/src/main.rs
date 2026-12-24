#![windows_subsystem = "windows"]
// photoview [picture]   Fast picture viewer (WIC decoder, GDI window). The other pictures of the folder are one key away.
// Left/Right, Space, Backspace, PgUp/PgDn: previous / next    Home/End: first / last    wheel: zoom    drag: pan
// double click, F: fit <-> 100%    1: 100%    R / Shift+R: turn right / left    Del: to the Recycle Bin    Esc: close
// Files use Rust Explorer's natural filename key. Only the shown picture is decoded (no neighbour preloading).
// Shown smaller than it is, the picture is scaled by WIC's high-quality filter, once per picture and size.
mod album;
mod cache;
mod decode;
mod editor;
mod frame;
mod toolbar;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Arc, atomic::{AtomicU32, Ordering::Relaxed}},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::GetDpiForSystem,
        Input::KeyboardAndMouse::*,
        Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, FOF_ALLOWUNDO, FO_DELETE, HDROP, SHFileOperationW, SHFILEOPSTRUCTW},
        WindowsAndMessaging::*,
    },
};

pub const EXTS: [&str; 11] = rustdows_common::assoc::PV_EXTS;
const WM_IMG: u32 = WM_APP + 1; // lparam = Box<(u32, Result<Img, String>)>
const WM_SCALED: u32 = WM_APP + 2; // lparam = Box<(u32, cache::ScaleKey, Vec<u8>)>
const TIMER_HQ: usize = 1;
const TIMER_BAR_HIDE: usize = 2;
const TIMER_TOAST: usize = 3;
const HQ_DELAY_MS: u32 = 80;
const FULL_SCALE_MAX_PIXELS: i64 = 4_000_000; // <= 16 MB caches full downscaled copy for instant panning
const BG: [u8; 3] = [24, 22, 22]; // BGR of rgb(22, 22, 24), the shared graphite
const VSYNC_VIEW: u8 = 0;
const VSYNC_FX: u8 = 1;

static GEN: AtomicU32 = AtomicU32::new(0); // newest load; older decodes that finish late are dropped
static SCALE_GEN: AtomicU32 = AtomicU32::new(0); // newest HQ scale; older results are dropped

struct App {
    files: Vec<PathBuf>,
    idx: usize,
    img: Option<Arc<decode::Img>>,
    note: String,
    zoom: Option<f64>, // None = fit
    off: (f64, f64),
    drag: Option<(i32, i32)>,
    drag_us: u64,
    vel: (f64, f64), // px/s flick inertia after mouse release
    zoom_sp: rustdows_common::spring::Spring,
    zoom_anchor: Option<(f64, f64, f64, f64)>, // (px, py, u, v) image point pinned under cursor while zooming
    slide_sp: rustdows_common::spring::Spring,
    anim_us: u64,
    font: isize,
    dpi: i32,
    small: cache::Scaled, // the picture (or visible slice) scaled by WIC, kept while it matches
    img_gen: u32, // bumped whenever `img` is replaced: the scaled copy is of the old pixels even at the same size (#510)
    pending_scale: Option<cache::ScaleKey>,
    immediate_hq: bool, // refine right away on open/fit/rotate instead of waiting for zoom/pan settle
    scratch: Vec<u8>,   // reused buffer for cropped DIB blits and fast downsampled previews
    last_title: String,
    ed: editor::EditorState,
    bar_alpha: rustdows_common::spring::Spring,
    bar_hover: Option<toolbar::BarAction>,
    toast: Option<(String, u64)>,
}
impl Default for App {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            idx: 0,
            img: None,
            note: String::new(),
            zoom: None,
            off: (0.0, 0.0),
            drag: None,
            drag_us: 0,
            vel: (0.0, 0.0),
            zoom_sp: rustdows_common::spring::Spring::new(1.0),
            zoom_anchor: None,
            slide_sp: rustdows_common::spring::Spring::new(0.0),
            anim_us: 0,
            font: 0,
            dpi: 96,
            small: cache::Scaled::default(),
            img_gen: 0,
            pending_scale: None,
            immediate_hq: false,
            scratch: Vec::new(),
            last_title: String::new(),
            ed: editor::EditorState::default(),
            bar_alpha: rustdows_common::spring::Spring::new(0.0),
            bar_hover: None,
            toast: None,
        }
    }
}
thread_local! { static APP: RefCell<App> = RefCell::new(App::default()) }

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn is_pic(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

fn open(hwnd: HWND, path: &Path) {
    let Some(dir) = path.parent() else { return };
    let mut files = album::sorted(std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_pic(p)));
    let idx = album::index_of(&files, path.as_os_str()).unwrap_or_else(|| {
        files.insert(0, path.to_path_buf());
        0
    });
    APP.with_borrow_mut(|a| (a.files, a.idx) = (files, idx));
    load(hwnd);
}

fn load(hwnd: HWND) {
    cancel_hq(hwnd);
    let Some(path) = APP.with_borrow_mut(|a| {
        (a.zoom, a.off, a.vel, a.zoom_anchor) = (None, (0.0, 0.0), (0.0, 0.0), None);
        a.small.clear();
        a.immediate_hq = true;
        a.note = "...".into();
        a.files.get(a.idx).cloned()
    }) else {
        return;
    };
    let g = GEN.fetch_add(1, Relaxed) + 1;
    let h = hwnd as isize;
    std::thread::spawn(move || {
        decode::com_init();
        let r = decode::decode(&path.to_string_lossy(), BG).map_err(|e| e.message());
        unsafe { PostMessageW(h as HWND, WM_IMG, 0, Box::into_raw(Box::new((g, r))) as isize) };
    });
    unsafe { InvalidateRect(hwnd, null(), 0) };
    title(hwnd);
}

fn go(hwnd: HWND, to: impl FnOnce(usize, usize) -> usize) {
    let dir = APP.with_borrow_mut(|a| {
        let n = to(a.idx, a.files.len());
        if !a.files.is_empty() && n != a.idx {
            let old = a.idx;
            a.idx = n;
            Some(if n > old { 1.0f32 } else { -1.0f32 })
        } else {
            None
        }
    });
    if let Some(sign) = dir {
        if rustdows_common::motion::enabled() {
            let dpi = APP.with_borrow(|a| a.dpi.max(96) as f32);
            APP.with_borrow_mut(|a| {
                a.slide_sp.snap(sign * 64.0 * dpi / 96.0);
                a.slide_sp.set_target(0.0);
                a.anim_us = rustdows_common::vsync::now_us();
            });
            rustdows_common::vsync::request(hwnd, VSYNC_VIEW);
        }
        load(hwnd);
    }
}

/// (scale, x, y) of the picture inside a client area of cw x ch.
fn view(a: &App, cw: f64, ch: f64) -> Option<(f64, f64, f64)> {
    let i = a.img.as_ref()?;
    let z = a.zoom.unwrap_or_else(|| (cw / i.w as f64).min(ch / i.h as f64).min(1.0));
    Some((z, (cw - i.w as f64 * z) / 2.0 + a.off.0 + a.slide_sp.value as f64, (ch - i.h as f64 * z) / 2.0 + a.off.1))
}

/// File, place in the folder, size and the zoom it is shown at.
fn title(hwnd: HWND) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let update = APP.with_borrow_mut(|a| {
        let t = match (a.files.get(a.idx), &a.img) {
            (Some(p), img) => {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let size = img.as_ref().map_or(String::new(), |i| format!("  {}x{}", i.w, i.h));
                let zoom = view(a, rc.right as f64, rc.bottom as f64).map_or(String::new(), |(z, _, _)| format!("  {} %", (z * 100.0).round()));
                format!("{name}  ({}/{}){size}{zoom}  - {}", a.idx + 1, a.files.len(), rustdows_common::t!("Просмотр фото", "Photo viewer", ja: "フォト ビューアー", pt: "Visualizador de fotos", zh: "图片查看器", es: "Visor de fotos", de: "Fotoanzeige", fr: "Visionneuse de photos", tr: "Fotoğraf görüntüleyici", tw: "相片檢視器", uk: "Перегляд фото"))
            }
            _ => rustdows_common::t!("Просмотр фото", "Photo viewer", ja: "フォト ビューアー", pt: "Visualizador de fotos", zh: "图片查看器", es: "Visor de fotos", de: "Fotoanzeige", fr: "Visionneuse de photos", tr: "Fotoğraf görüntüleyici", tw: "相片檢視器", uk: "Перегляд фото").into(),
        };
        if t == a.last_title {
            None
        } else {
            a.last_title = t.clone();
            Some(t)
        }
    });
    if let Some(t) = update {
        unsafe { SetWindowTextW(hwnd, wide(&t).as_ptr()) };
    }
}

/// Source and destination rectangles for `StretchDIBits`, clipped to the visible client area.
/// `src_y` is top-down; convert with `gdi_src_y(sh)` before passing to `StretchDIBits`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct BlitRect {
    dst_x: i32,
    dst_y: i32,
    dst_w: i32,
    dst_h: i32,
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
}

impl BlitRect {
    /// StretchDIBits measures ySrc from the bottom of the DIB even when biHeight is negative (top-down).
    const fn gdi_src_y(self, sh: i32) -> i32 {
        sh - (self.src_y + self.src_h)
    }
}

/// Clips a `sw` x `sh` DIB drawn at `(x, y)` with scale `(sx, sy)` to the client area `cw` x `ch`.
/// Keeps `StretchDIBits` near the window size so GDI's `COLORONCOLOR` 32,767 px stretch limit never blanks
/// wide images or deeply zoomed views.
fn clip_blit(cw: i32, ch: i32, sw: i32, sh: i32, x: f64, y: f64, sx: f64, sy: f64) -> Option<BlitRect> {
    if cw <= 0 || ch <= 0 || sw <= 0 || sh <= 0 || sx <= 0.0 || sy <= 0.0 {
        return None;
    }
    let axis = |c: i32, s: i32, origin: f64, scale: f64| -> Option<(i32, i32, i32, i32)> {
        let s0 = ((-origin) / scale).floor().clamp(0.0, s as f64) as i32;
        let s1 = ((c as f64 - origin) / scale).ceil().clamp(0.0, s as f64) as i32;
        if s0 >= s1 {
            return None;
        }
        let d0 = (origin + s0 as f64 * scale + 0.5).floor();
        let d1 = (origin + s1 as f64 * scale + 0.5).floor();
        let dw = (d1 - d0) as i32;
        if dw <= 0 {
            return None;
        }
        Some((d0 as i32, dw, s0, s1 - s0))
    };
    let (dst_x, dst_w, src_x, src_w) = axis(cw, sw, x, sx)?;
    let (dst_y, dst_h, src_y, src_h) = axis(ch, sh, y, sy)?;
    Some(BlitRect { dst_x, dst_y, dst_w, dst_h, src_x, src_y, src_w, src_h })
}

fn wheel_zoom_factor(delta: i16) -> f64 {
    1.15_f64.powf(delta as f64 / 120.0)
}

/// The wheel stops at the fitted size (or 100 % for a small picture): below it the picture just shrank away (#1511).
fn zoomed(z: f64, k: f64, fit: f64) -> f64 {
    (z * k).clamp(fit.min(1.0).min(z), 32.0)
}

/// Fast nearest-neighbour sampler into `out` (top-down BGRA) used as an instant preview when the source
/// rectangle exceeds GDI's 32,767 px `COLORONCOLOR` limit before the background WIC copy arrives.
fn nearest_sample(src: &[u8], sw: i32, rx: i32, ry: i32, rw: i32, rh: i32, dw: i32, dh: i32, out: &mut Vec<u8>) {
    if rw <= 0 || rh <= 0 || dw <= 0 || dh <= 0 {
        out.clear();
        return;
    }
    let total = dw as usize * dh as usize * 4;
    out.resize(total, 0);
    let src_stride = sw as usize;
    let dst_w = dw as usize;
    for dy in 0..dh as usize {
        let sy = ry as usize + ((dy as u64 * rh as u64) / dh as u64) as usize;
        let srow = sy * src_stride + rx as usize;
        let drow = dy * dst_w;
        for dx in 0..dst_w {
            let sx = srow + ((dx as u64 * rw as u64) / dw as u64) as usize;
            let s = sx * 4;
            let d = (drow + dx) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

fn cancel_hq(hwnd: HWND) {
    SCALE_GEN.fetch_add(1, Relaxed);
    APP.with_borrow_mut(|a| a.pending_scale = None);
    unsafe { KillTimer(hwnd, TIMER_HQ) };
}

fn spawn_hq_scale(hwnd: HWND, img: Arc<decode::Img>, key: cache::ScaleKey) {
    let g = SCALE_GEN.fetch_add(1, Relaxed) + 1;
    let h = hwnd as isize;
    std::thread::spawn(move || {
        decode::com_init();
        if g != SCALE_GEN.load(Relaxed) {
            return;
        }
        let Some(px) = decode::scaled_rect(&img, key.src_x, key.src_y, key.src_w, key.src_h, key.dst_w, key.dst_h) else {
            return;
        };
        if g != SCALE_GEN.load(Relaxed) {
            return;
        }
        let ptr = Box::into_raw(Box::new((g, key, px)));
        if unsafe { PostMessageW(h as HWND, WM_SCALED, 0, ptr as isize) } == 0 {
            drop(unsafe { Box::from_raw(ptr) });
        }
    });
}

/// Computes the desired WIC cache key when zoomed out (`z < 1.0`), along with the full-image clipped blit rect
/// and whether the key covers the whole picture (allowing instant panning without re-scaling).
fn wanted_scale(a: &App, cw: i32, ch: i32) -> Option<(cache::ScaleKey, BlitRect, bool)> {
    let (z, x, y) = view(a, cw as f64, ch as f64)?;
    if z >= 1.0 {
        return None;
    }
    let i = a.img.as_ref()?;
    let (dw, dh) = ((i.w as f64 * z).round() as i32, (i.h as f64 * z).round() as i32);
    let r = clip_blit(cw, ch, i.w, i.h, x, y, z, z)?;
    if dw > 0 && dh > 0 && (dw as i64) * (dh as i64) <= FULL_SCALE_MAX_PIXELS {
        Some((cache::ScaleKey::full(a.img_gen, i.w, i.h, dw, dh), r, true))
    } else {
        let key = cache::ScaleKey { shot: a.img_gen, src_x: r.src_x, src_y: r.src_y, src_w: r.src_w, src_h: r.src_h, dst_w: r.dst_w, dst_h: r.dst_h };
        Some((key, r, false))
    }
}

unsafe fn blit_dib(mem: HDC, sw: i32, sh: i32, px: &[u8], dst_x: i32, dst_y: i32, dst_w: i32, dst_h: i32, src_x: i32, src_y_gdi: i32, src_w: i32, src_h: i32) {
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: sw, biHeight: -sh, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..std::mem::zeroed() };
        SetStretchBltMode(mem, COLORONCOLOR as _);
        SetBrushOrgEx(mem, 0, 0, null_mut());
        StretchDIBits(mem, dst_x, dst_y, dst_w, dst_h, src_x, src_y_gdi, src_w, src_h, px.as_ptr() as _, &bi, DIB_RGB_COLORS, SRCCOPY);
    }
}

fn app_scale(a: &App) -> f32 {
    (a.dpi as f32 / 96.0).max(1.0)
}

fn bar_layout(a: &App, cw: i32, ch: i32) -> toolbar::BarLayout {
    let sc = app_scale(a);
    let y_off = ((1.0 - a.bar_alpha.value.clamp(0.0, 1.0)) * 18.0 * sc).round() as i32;
    toolbar::build_layout(cw, ch, a.ed.active_mode(), sc, y_off)
}

unsafe fn show_toolbar(hwnd: HWND) {
    let (need_anim, hide_timer) = APP.with_borrow_mut(|a| {
        if a.img.is_none() {
            return (false, false);
        }
        a.bar_alpha.set_target(1.0);
        let moving = (a.bar_alpha.value - 1.0).abs() > 0.01;
        if !rustdows_common::motion::enabled() {
            a.bar_alpha.snap(1.0);
        }
        (moving && rustdows_common::motion::enabled(), a.ed.active_mode() == editor::EditorMode::View)
    });
    if hide_timer {
        unsafe { SetTimer(hwnd, TIMER_BAR_HIDE, 2500, None) };
    } else {
        unsafe { KillTimer(hwnd, TIMER_BAR_HIDE) };
    }
    if need_anim {
        rustdows_common::vsync::request(hwnd, VSYNC_VIEW);
    }
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

unsafe fn show_toast(hwnd: HWND, msg: &str) {
    let until = rustdows_common::vsync::now_us() + 2_200_000;
    APP.with_borrow_mut(|a| a.toast = Some((msg.to_string(), until)));
    unsafe {
        SetTimer(hwnd, TIMER_TOAST, 2250, None);
        InvalidateRect(hwnd, null(), 0);
    }
}

fn flattened_current(a: &App) -> Option<decode::Img> {
    let img = a.img.as_ref()?;
    if a.ed.strokes.is_empty() {
        Some(decode::Img { w: img.w, h: img.h, bgra: img.bgra.clone() })
    } else {
        Some(editor::bake_strokes(img, &a.ed.strokes))
    }
}

fn edited_save_path(orig: &Path, suffix: &str) -> PathBuf {
    let stem = orig.file_stem().unwrap_or_default().to_string_lossy();
    let dir = orig.parent().unwrap_or_else(|| Path::new("."));
    dir.join(format!("{stem}{suffix}.png"))
}

fn wallpaper_save_path(orig: &Path) -> PathBuf {
    let stem = orig.file_stem().unwrap_or_default().to_string_lossy();
    let base = std::env::var_os("LOCALAPPDATA")
        .map(|l| PathBuf::from(l).join(r"Rustdows\wallpapers"))
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("{stem}_wall.png"))
}

unsafe fn handle_bar_action(hwnd: HWND, act: toolbar::BarAction) {
    use toolbar::BarAction as BA;
    let mut need_title = false;
    let mut toast: Option<&'static str> = None;
    let mut do_copy: Option<decode::Img> = None;
    let mut do_save: Option<(PathBuf, decode::Img)> = None;
    let mut do_wall: Option<(PathBuf, Option<decode::Img>)> = None;
    APP.with_borrow_mut(|a| match act {
        BA::Crop => {
            if let Some(i) = a.img.as_ref() {
                if a.ed.active_mode() == editor::EditorMode::Crop {
                    a.ed.mode = Some(editor::EditorMode::View);
                    a.ed.crop = None;
                } else {
                    a.ed.mode = Some(editor::EditorMode::Crop);
                    a.ed.crop = Some(editor::CropRect::default_inset(i.w, i.h));
                    (a.zoom, a.off, a.vel, a.zoom_anchor) = (None, (0.0, 0.0), (0.0, 0.0), None);
                }
                a.ed.crop_drag = None;
            }
        }
        BA::Markup => {
            a.ed.mode = Some(if a.ed.active_mode() == editor::EditorMode::Markup {
                editor::EditorMode::View
            } else {
                editor::EditorMode::Markup
            });
            a.ed.active_stroke = None;
        }
        BA::Rotate => {
            if let Some(i) = a.img.clone() {
                a.ed.undo_imgs.push(i.clone());
                a.ed.redo_imgs.clear();
                a.img = Some(Arc::new(decode::turned(&i, true)));
                a.img_gen = a.img_gen.wrapping_add(1);
                (a.zoom, a.off) = (None, (0.0, 0.0));
                a.small.clear();
                a.immediate_hq = true;
                a.ed.dirty = true;
                need_title = true;
            }
        }
        BA::Copy => {
            do_copy = flattened_current(a);
        }
        BA::Save => {
            if let (Some(src), Some(img)) = (a.files.get(a.idx), flattened_current(a)) {
                let dst = if a.ed.dirty || !a.ed.strokes.is_empty() {
                    edited_save_path(src, "_edited")
                } else {
                    edited_save_path(src, "_copy")
                };
                do_save = Some((dst, img));
            }
        }
        BA::Wallpaper => {
            if let Some(src) = a.files.get(a.idx) {
                if a.ed.dirty || !a.ed.strokes.is_empty() {
                    do_wall = Some((wallpaper_save_path(src), flattened_current(a)));
                } else {
                    do_wall = Some((src.clone(), None));
                }
            }
        }
        BA::CropApply => {
            if let (Some(i), Some(cr)) = (a.img.clone(), a.ed.crop) {
                if let Some(cropped) = editor::apply_crop(&i, cr) {
                    a.ed.undo_imgs.push(i);
                    a.ed.redo_imgs.clear();
                    a.img = Some(Arc::new(cropped));
                    a.img_gen = a.img_gen.wrapping_add(1);
                    (a.zoom, a.off) = (None, (0.0, 0.0));
                    a.small.clear();
                    a.immediate_hq = true;
                    a.ed.dirty = true;
                    need_title = true;
                    toast = Some(rustdows_common::t!("Обрезано", "Cropped", tr: "Kırpıldı", tw: "已裁切"));
                }
            }
            a.ed.mode = Some(editor::EditorMode::View);
            a.ed.crop = None;
            a.ed.crop_drag = None;
        }
        BA::CropCancel => {
            a.ed.mode = Some(editor::EditorMode::View);
            a.ed.crop = None;
            a.ed.crop_drag = None;
        }
        BA::Tool(t) => {
            a.ed.tool = t;
        }
        BA::Undo => {
            if let Some(st) = a.ed.strokes.pop() {
                a.ed.redo_strokes.push(st);
            } else if let Some(prev) = a.ed.undo_imgs.pop() {
                if let Some(cur) = a.img.clone() {
                    a.ed.redo_imgs.push(cur);
                }
                a.img = Some(prev);
                a.img_gen = a.img_gen.wrapping_add(1);
                (a.zoom, a.off) = (None, (0.0, 0.0));
                a.small.clear();
                a.immediate_hq = true;
                need_title = true;
            }
        }
        BA::MarkupApply => {
            if !a.ed.strokes.is_empty() {
                if let Some(i) = a.img.clone() {
                    let baked = editor::bake_strokes(&i, &a.ed.strokes);
                    a.ed.undo_imgs.push(i);
                    a.ed.redo_imgs.clear();
                    a.img = Some(Arc::new(baked));
                    a.img_gen = a.img_gen.wrapping_add(1);
                    a.small.clear();
                    a.immediate_hq = true;
                    a.ed.strokes.clear();
                    a.ed.redo_strokes.clear();
                    a.ed.dirty = true;
                }
            }
            a.ed.mode = Some(editor::EditorMode::View);
            a.ed.active_stroke = None;
        }
        BA::Color(i) => {
            a.ed.color_idx = i.min(6);
        }
        BA::Width(i) => {
            a.ed.width_idx = i.min(2);
        }
    });
    if let Some(img) = do_copy {
        toast = Some(if unsafe { editor::copy_image_to_clipboard(hwnd, &img) } {
            rustdows_common::t!("Скопировано", "Copied to clipboard", tr: "Panoya kopyalandı", tw: "已複製到剪貼簿")
        } else {
            rustdows_common::t!("Не удалось скопировать", "Copy failed", tr: "Kopyalanamadı", tw: "複製失敗")
        });
    }
    if let Some((dst, img)) = do_save {
        match editor::save_image(&dst, &img) {
            Ok(()) => {
                APP.with_borrow_mut(|a| a.ed.dirty = false);
                toast = Some(rustdows_common::t!("Сохранено", "Saved", tr: "Kaydedildi", tw: "已儲存"));
            }
            Err(_) => {
                toast = Some(rustdows_common::t!("Не удалось сохранить", "Save failed", tr: "Kaydedilemedi", tw: "儲存失敗"));
            }
        }
    }
    if let Some((dst, maybe_img)) = do_wall {
        let ready = match maybe_img {
            Some(img) => editor::save_image(&dst, &img).is_ok(),
            None => dst.is_file(),
        };
        if ready && rustdows_common::wallpaper::set(&dst.to_string_lossy()) {
            toast = Some(rustdows_common::t!("Обои установлены", "Wallpaper updated", tr: "Duvar kağıdı ayarlandı", tw: "桌布已更新"));
        } else {
            toast = Some(rustdows_common::t!("Не удалось установить обои", "Could not set wallpaper", tr: "Duvar kağıdı ayarlanamadı", tw: "無法設定桌布"));
        }
    }
    if need_title {
        title(hwnd);
    }
    if let Some(msg) = toast {
        unsafe { show_toast(hwnd, msg) };
    }
    unsafe { show_toolbar(hwnd) };
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let (cw, ch) = (rc.right, rc.bottom);
        let mem = CreateCompatibleDC(dc);
        let bmp = CreateCompatibleBitmap(dc, cw, ch);
        let old = SelectObject(mem, bmp);
        let b = CreateSolidBrush(BG[2] as u32 | (BG[1] as u32) << 8 | (BG[0] as u32) << 16);
        FillRect(mem, &rc, b);
        DeleteObject(b as _);
        let mut start_hq: Option<(Arc<decode::Img>, cache::ScaleKey)> = None;
        let mut arm_timer = false;
        APP.with_borrow_mut(|a| {
            let mut view_info: Option<(f64, f64, f64)> = None;
            if let Some((z, x, y)) = view(a, cw as f64, ch as f64) {
                view_info = Some((z, x, y));
                let Some(i) = a.img.clone() else { return };
                if z < 1.0 {
                    let Some((key, r, is_full)) = wanted_scale(a, cw, ch) else { return };
                    if let Some(p) = a.small.get(key) {
                        if is_full {
                            if let Some(fr) = clip_blit(cw, ch, key.dst_w, key.dst_h, x, y, 1.0, 1.0) {
                                blit_dib(mem, key.dst_w, key.dst_h, p, fr.dst_x, fr.dst_y, fr.dst_w, fr.dst_h, fr.src_x, fr.gdi_src_y(key.dst_h), fr.src_w, fr.src_h);
                            }
                        } else {
                            blit_dib(mem, key.dst_w, key.dst_h, p, r.dst_x, r.dst_y, r.dst_w, r.dst_h, 0, 0, key.dst_w, key.dst_h);
                        }
                    } else {
                        // Instant preview while WIC refines off the UI thread.
                        if r.src_w >= 32768 || r.src_h >= 32768 || r.dst_w >= 32768 || r.dst_h >= 32768 {
                            nearest_sample(&i.bgra, i.w, r.src_x, r.src_y, r.src_w, r.src_h, r.dst_w, r.dst_h, &mut a.scratch);
                            blit_dib(mem, r.dst_w, r.dst_h, &a.scratch, r.dst_x, r.dst_y, r.dst_w, r.dst_h, 0, 0, r.dst_w, r.dst_h);
                        } else if i.w > r.src_w * 2 {
                            decode::crop_bgra(&i.bgra, i.w, r.src_x, r.src_y, r.src_w, r.src_h, &mut a.scratch);
                            blit_dib(mem, r.src_w, r.src_h, &a.scratch, r.dst_x, r.dst_y, r.dst_w, r.dst_h, 0, 0, r.src_w, r.src_h);
                        } else {
                            blit_dib(mem, i.w, i.h, &i.bgra, r.dst_x, r.dst_y, r.dst_w, r.dst_h, r.src_x, r.gdi_src_y(i.h), r.src_w, r.src_h);
                        }
                        if a.pending_scale != Some(key) {
                            let animating = a.zoom_anchor.is_some() || a.vel.0.abs() > 1.0 || a.vel.1.abs() > 1.0 || a.slide_sp.value.abs() > 0.5;
                            if a.immediate_hq {
                                a.immediate_hq = false;
                                a.pending_scale = Some(key);
                                start_hq = Some((i, key));
                            } else if !animating {
                                arm_timer = true;
                            }
                        }
                    }
                } else if let Some(r) = clip_blit(cw, ch, i.w, i.h, x, y, z, z) {
                    if i.w > r.src_w * 2 {
                        decode::crop_bgra(&i.bgra, i.w, r.src_x, r.src_y, r.src_w, r.src_h, &mut a.scratch);
                        blit_dib(mem, r.src_w, r.src_h, &a.scratch, r.dst_x, r.dst_y, r.dst_w, r.dst_h, 0, 0, r.src_w, r.src_h);
                    } else {
                        blit_dib(mem, i.w, i.h, &i.bgra, r.dst_x, r.dst_y, r.dst_w, r.dst_h, r.src_x, r.gdi_src_y(i.h), r.src_w, r.src_h);
                    }
                }
            } else {
                SelectObject(mem, a.font as _);
                SetBkMode(mem, TRANSPARENT as _);
                SetTextColor(mem, 0x93_8e_8e);
                let mut r = rc;
                let t = wide(if a.files.is_empty() { rustdows_common::t!("Откройте фото этой программой или перетащите его сюда", "Open a picture with this program, or drop one here", ja: "このプログラムで画像を開くか、ここにドロップしてください", pt: "Abra uma imagem com este programa ou solte uma aqui", zh: "用它打开一张图片，或把图片拖到这里", es: "Abre una imagen con este programa o suéltala aquí", de: "Öffnen Sie ein Bild mit diesem Programm oder ziehen Sie eines hierher", fr: "Ouvrez une image avec ce programme ou déposez-la ici", tr: "Bu programla bir resim aç veya buraya sürükle", tw: "使用此程式開啟圖片，或將圖片拖曳至此", uk: "Відкрийте фото цією програмою або перетягніть його сюди") } else { &a.note });
                DrawTextW(mem, t.as_ptr(), -1, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
            let sc = app_scale(a);
            if let Some((z, x, y)) = view_info {
                for st in &a.ed.strokes {
                    editor::draw_stroke_dc(mem, Some(mem), st, x as f32, y as f32, z as f32);
                }
                if let Some(st) = &a.ed.active_stroke {
                    editor::draw_stroke_dc(mem, Some(mem), st, x as f32, y as f32, z as f32);
                }
                if a.ed.active_mode() == editor::EditorMode::Crop {
                    if let Some(crop) = a.ed.crop {
                        let (l, t) = editor::img_to_screen(crop.left as f64, crop.top as f64, x, y, z);
                        let (r, b) = editor::img_to_screen(crop.right as f64, crop.bottom as f64, x, y, z);
                        toolbar::paint_crop_overlay(mem, cw, ch, [l, t, r, b], crop, sc);
                    }
                }
                if a.bar_alpha.value > 0.02 {
                    let layout = bar_layout(a, cw, ch);
                    toolbar::paint_toolbar(mem, &layout, &a.ed, a.bar_hover, a.bar_alpha.value, sc);
                }
            }
            if let Some((ref msg, until)) = a.toast {
                if rustdows_common::vsync::now_us() < until {
                    toolbar::paint_toast(mem, cw, msg, sc);
                } else {
                    a.toast = None;
                }
            }
        });
        if let Some((img, key)) = start_hq {
            spawn_hq_scale(hwnd, img, key);
        } else if arm_timer {
            SetTimer(hwnd, TIMER_HQ, HQ_DELAY_MS, None);
        }
        BitBlt(dc, 0, 0, cw, ch, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        DeleteObject(bmp as _);
        DeleteDC(mem);
        EndPaint(hwnd, &ps);
    }
}

/// Moves the current file to the Recycle Bin (Explorer asks first) and shows the next picture.
fn delete_current(hwnd: HWND) {
    let Some(p) = APP.with_borrow(|a| a.files.get(a.idx).cloned()) else { return };
    let mut from = wide(&p.to_string_lossy());
    from.push(0); // the list ends with a double NUL
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    (op.hwnd, op.wFunc, op.pFrom, op.fFlags) = (hwnd, FO_DELETE, from.as_ptr(), FOF_ALLOWUNDO as u16);
    if unsafe { SHFileOperationW(&mut op) } == 0 && op.fAnyOperationsAborted == 0 {
        APP.with_borrow_mut(|a| {
            a.files.remove(a.idx);
            a.idx = a.idx.min(a.files.len().saturating_sub(1));
            a.img = None;
        });
        load(hwnd);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == rustdows_common::style::msg() {
            frame::refresh(hwnd);
            rustdows_common::icons::apply(hwnd, 1);
            return 0;
        }
        let client = || {
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            (rc.right as f64, rc.bottom as f64)
        };
        match msg {
            WM_CREATE => {
                let dpi = GetDpiForSystem() as i32;
                let f = CreateFontW(-(18 * dpi / 96), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::sans_face()).as_ptr());
                APP.with_borrow_mut(|a| (a.dpi, a.font) = (dpi, f as isize));
                DragAcceptFiles(hwnd, 1);
                0
            }
            WM_THEMECHANGED | WM_SETTINGCHANGE => {
                let result = DefWindowProcW(hwnd, msg, wp, lp);
                frame::refresh(hwnd);
                result
            }
            WM_PAINT => {
                paint(hwnd);
                0
            }
            WM_ERASEBKGND => 1,
            WM_SIZE => {
                InvalidateRect(hwnd, null(), 0);
                title(hwnd); // a fitted picture changes its zoom with the window
                0
            }
            WM_DROPFILES => {
                let d = wp as HDROP;
                let mut buf = [0u16; 1024];
                let n = DragQueryFileW(d, 0, buf.as_mut_ptr(), buf.len() as u32) as usize;
                DragFinish(d);
                open(hwnd, Path::new(&String::from_utf16_lossy(&buf[..n])));
                0
            }
            WM_IMG => {
                let (g, r) = *Box::from_raw(lp as *mut (u32, Result<decode::Img, String>));
                if g == GEN.load(Relaxed) {
                    cancel_hq(hwnd);
                    APP.with_borrow_mut(|a| match r {
                        Ok(i) => {
                            a.img_gen = a.img_gen.wrapping_add(1); // new pixels: the scaled copy is stale even at the same size (#510)
                            a.small.clear();
                            a.immediate_hq = true;
                            a.ed.reset_for_new_image();
                            if a.bar_alpha.target > 0.5 || std::env::args().any(|s| s == "--edit") {
                                a.bar_alpha.set_target(1.0);
                            }
                            (a.img, a.note) = (Some(Arc::new(i)), String::new())
                        }
                        Err(e) => (a.img, a.note) = (None, rustdows_common::tf!("Не удалось открыть это изображение: {}", "Cannot open this picture: {}", ja: "この画像を開けません: {}", pt: "Não foi possível abrir esta imagem: {}", zh: "无法打开这张图片：{}", es: "No se puede abrir esta imagen: {}", de: "Dieses Bild kann nicht geöffnet werden: {}", fr: "Impossible d’ouvrir cette image : {}", tr: "Bu resim açılamadı: {}", tw: "無法開啟此圖片：{}", uk: "Не вдалося відкрити це зображення: {}", e)),
                    });
                    InvalidateRect(hwnd, null(), 0);
                    title(hwnd);
                }
                0
            }
            WM_SCALED => {
                let (g, key, px) = *Box::from_raw(lp as *mut (u32, cache::ScaleKey, Vec<u8>));
                if g == SCALE_GEN.load(Relaxed) {
                    let applied = APP.with_borrow_mut(|a| {
                        if a.img_gen == key.shot {
                            a.small.set(key, px);
                            a.pending_scale = None;
                            true
                        } else {
                            false
                        }
                    });
                    if applied {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                0
            }
            WM_TIMER => {
                if wp == TIMER_HQ {
                    KillTimer(hwnd, TIMER_HQ);
                    let (cw, ch) = client();
                    let job = APP.with_borrow_mut(|a| {
                        let (key, _, _) = wanted_scale(a, cw as i32, ch as i32)?;
                        if a.small.get(key).is_some() || a.pending_scale == Some(key) {
                            return None;
                        }
                        let img = a.img.clone()?;
                        a.pending_scale = Some(key);
                        Some((img, key))
                    });
                    if let Some((img, key)) = job {
                        spawn_hq_scale(hwnd, img, key);
                    }
                } else if wp == TIMER_BAR_HIDE {
                    KillTimer(hwnd, TIMER_BAR_HIDE);
                    let hide = APP.with_borrow_mut(|a| {
                        if a.ed.active_mode() == editor::EditorMode::View && a.bar_hover.is_none() {
                            a.bar_alpha.set_target(0.0);
                            true
                        } else {
                            false
                        }
                    });
                    if hide {
                        if rustdows_common::motion::enabled() {
                            rustdows_common::vsync::request(hwnd, VSYNC_VIEW);
                        } else {
                            APP.with_borrow_mut(|a| a.bar_alpha.snap(0.0));
                        }
                        InvalidateRect(hwnd, null(), 0);
                    }
                } else if wp == TIMER_TOAST {
                    KillTimer(hwnd, TIMER_TOAST);
                    APP.with_borrow_mut(|a| a.toast = None);
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            }
            WM_MOUSEWHEEL => {
                let mut p = POINT { x: (lp & 0xFFFF) as i16 as i32, y: (lp >> 16) as i16 as i32 };
                ScreenToClient(hwnd, &mut p);
                let (cw, ch) = client();
                let k = wheel_zoom_factor((wp >> 16) as i16);
                cancel_hq(hwnd);
                let animate = rustdows_common::motion::enabled();
                let started = APP.with_borrow_mut(|a| {
                    a.immediate_hq = false;
                    a.vel = (0.0, 0.0);
                    let (Some(i), Some((z, x, y))) = (&a.img, view(a, cw, ch)) else { return false };
                    let fit = (cw / i.w as f64).min(ch / i.h as f64);
                    let base_z = if a.zoom_anchor.is_some() { a.zoom_sp.target as f64 } else { z };
                    let z2 = zoomed(base_z, k, fit);
                    let (u, v) = ((p.x as f64 - x) / z, (p.y as f64 - y) / z);
                    if animate {
                        if a.zoom_anchor.is_none() {
                            a.zoom_sp.snap(z as f32);
                        }
                        a.zoom_sp.set_target(z2 as f32);
                        a.zoom_anchor = Some((p.x as f64, p.y as f64, u, v));
                        a.zoom = Some(a.zoom_sp.value as f64);
                        a.anim_us = rustdows_common::vsync::now_us();
                        true
                    } else {
                        a.zoom_anchor = None;
                        a.off = (p.x as f64 - u * z2 - (cw - i.w as f64 * z2) / 2.0, p.y as f64 - v * z2 - (ch - i.h as f64 * z2) / 2.0);
                        a.zoom = Some(z2);
                        false
                    }
                });
                if started {
                    rustdows_common::vsync::request(hwnd, VSYNC_VIEW);
                }
                InvalidateRect(hwnd, null(), 0);
                title(hwnd);
                0
            }
            WM_LBUTTONDOWN => {
                let (x, y) = ((lp & 0xFFFF) as i16 as i32, (lp >> 16) as i16 as i32);
                let (cw, ch) = client();
                let bar_hit = APP.with_borrow(|a| {
                    if a.img.is_none() || a.bar_alpha.value < 0.2 {
                        return (false, None);
                    }
                    let layout = bar_layout(a, cw as i32, ch as i32);
                    (toolbar::hits_chrome(&layout, x, y), toolbar::hit_test(&layout, x, y))
                });
                if bar_hit.0 {
                    if let Some(act) = bar_hit.1 {
                        handle_bar_action(hwnd, act);
                    }
                    return 0;
                }
                let handled = APP.with_borrow_mut(|a| {
                    let (Some(img), Some((z, ix0, iy0))) = (a.img.as_ref(), view(a, cw, ch)) else { return false };
                    let (ix_f, iy_f) = editor::screen_to_img(x as f64, y as f64, ix0, iy0, z);
                    let (ix, iy) = ((ix_f.round() as i32).clamp(0, img.w), (iy_f.round() as i32).clamp(0, img.h));
                    match a.ed.active_mode() {
                        editor::EditorMode::Crop => {
                            if let Some(cr) = a.ed.crop {
                                let (l, t) = editor::img_to_screen(cr.left as f64, cr.top as f64, ix0, iy0, z);
                                let (r, b) = editor::img_to_screen(cr.right as f64, cr.bottom as f64, ix0, iy0, z);
                                let rad = 10.0 * app_scale(a) as f64;
                                if let Some(h) = editor::hit_crop_handle([l, t, r, b], x as f64, y as f64, rad) {
                                    a.ed.crop_drag = Some(editor::CropDrag::Resize { handle: h, orig: cr });
                                    return true;
                                }
                                if cr.contains(ix, iy) {
                                    a.ed.crop_drag = Some(editor::CropDrag::Move { start_x: ix, start_y: iy, orig: cr });
                                    return true;
                                }
                            }
                            a.ed.crop = Some(editor::CropRect::from_corners(ix, iy, ix, iy));
                            a.ed.crop_drag = Some(editor::CropDrag::New { ax: ix, ay: iy });
                            true
                        }
                        editor::EditorMode::Markup => {
                            let pt = (ix_f as f32, iy_f as f32);
                            let color = a.ed.color();
                            let width = a.ed.width();
                            a.ed.active_stroke = Some(match a.ed.tool {
                                editor::MarkupTool::Pen => editor::MarkupStroke::Pen { pts: vec![pt], color, width },
                                editor::MarkupTool::Highlighter => editor::MarkupStroke::Highlighter { pts: vec![pt], color, width },
                                editor::MarkupTool::Rect => editor::MarkupStroke::Rect { a: pt, b: pt, color, width },
                                editor::MarkupTool::Arrow => editor::MarkupStroke::Arrow { a: pt, b: pt, color, width },
                                editor::MarkupTool::Blur => editor::MarkupStroke::Blur { a: pt, b: pt },
                            });
                            true
                        }
                        editor::EditorMode::View => false,
                    }
                });
                SetCapture(hwnd);
                if handled {
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                rustdows_common::vsync::cancel(VSYNC_VIEW);
                let now = rustdows_common::vsync::now_us();
                APP.with_borrow_mut(|a| {
                    a.drag = Some((x, y));
                    a.drag_us = now;
                    a.vel = (0.0, 0.0);
                    a.zoom_anchor = None;
                });
                0
            }
            WM_MOUSEMOVE => {
                let (x, y) = ((lp & 0xFFFF) as i16 as i32, (lp >> 16) as i16 as i32);
                let (cw, ch) = client();
                show_toolbar(hwnd);
                let now = rustdows_common::vsync::now_us();
                let (moved, hover_changed) = APP.with_borrow_mut(|a| {
                    let new_hover = if a.img.is_some() && a.bar_alpha.value > 0.2 {
                        let layout = bar_layout(a, cw as i32, ch as i32);
                        toolbar::hit_test(&layout, x, y)
                    } else {
                        None
                    };
                    let hc = std::mem::replace(&mut a.bar_hover, new_hover) != new_hover;
                    if let (Some(img), Some((z, ix0, iy0))) = (a.img.as_ref(), view(a, cw, ch)) {
                        let (ix_f, iy_f) = editor::screen_to_img(x as f64, y as f64, ix0, iy0, z);
                        let (ix, iy) = ((ix_f.round() as i32).clamp(0, img.w), (iy_f.round() as i32).clamp(0, img.h));
                        if let Some(drag) = a.ed.crop_drag {
                            a.ed.crop = Some(match drag {
                                editor::CropDrag::New { ax, ay } => editor::CropRect::from_corners(ax, ay, ix, iy),
                                editor::CropDrag::Resize { handle, orig } => editor::resize_crop(orig, handle, ix, iy, img.w, img.h),
                                editor::CropDrag::Move { start_x, start_y, orig } => editor::move_crop(orig, start_x, start_y, ix, iy, img.w, img.h),
                            });
                            return (true, hc);
                        }
                        if let Some(st) = a.ed.active_stroke.as_mut() {
                            let pt = (ix_f.clamp(0.0, img.w as f64) as f32, iy_f.clamp(0.0, img.h as f64) as f32);
                            match st {
                                editor::MarkupStroke::Pen { pts, .. } | editor::MarkupStroke::Highlighter { pts, .. } => pts.push(pt),
                                editor::MarkupStroke::Rect { b, .. } | editor::MarkupStroke::Arrow { b, .. } | editor::MarkupStroke::Blur { b, .. } => *b = pt,
                            }
                            return (true, hc);
                        }
                    }
                    let Some((px, py)) = a.drag else { return (false, hc) };
                    a.immediate_hq = false;
                    let (dx, dy) = ((x - px) as f64, (y - py) as f64);
                    a.off = (a.off.0 + dx, a.off.1 + dy);
                    let dt = now.saturating_sub(a.drag_us).max(1_000) as f64 / 1_000_000.0;
                    if dt < 0.15 {
                        a.vel = (a.vel.0 * 0.4 + (dx / dt) * 0.6, a.vel.1 * 0.4 + (dy / dt) * 0.6);
                    } else {
                        a.vel = (0.0, 0.0);
                    }
                    a.drag_us = now;
                    a.drag = Some((x, y));
                    (true, hc)
                });
                if moved || hover_changed {
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            }
            WM_LBUTTONUP => {
                ReleaseCapture();
                let now = rustdows_common::vsync::now_us();
                let (ed_changed, flick) = APP.with_borrow_mut(|a| {
                    let mut ec = false;
                    if a.ed.crop_drag.take().is_some() {
                        ec = true;
                    }
                    if let Some(st) = a.ed.active_stroke.take() {
                        a.ed.strokes.push(st);
                        a.ed.redo_strokes.clear();
                        ec = true;
                    }
                    a.drag = None;
                    let recent = now.saturating_sub(a.drag_us) < 80_000;
                    let speed = (a.vel.0 * a.vel.0 + a.vel.1 * a.vel.1).sqrt();
                    let fl = if rustdows_common::motion::enabled() && recent && speed > 80.0 && a.ed.active_mode() == editor::EditorMode::View {
                        a.anim_us = now;
                        true
                    } else {
                        a.vel = (0.0, 0.0);
                        false
                    };
                    (ec, fl)
                });
                if ed_changed {
                    InvalidateRect(hwnd, null(), 0);
                }
                if flick {
                    rustdows_common::vsync::request(hwnd, VSYNC_VIEW);
                }
                0
            }
            m if m == rustdows_common::vsync::WM_APP_VSYNC => {
                if wp == VSYNC_FX as usize {
                    rustdows_common::win_fx::on_vsync(hwnd, VSYNC_FX);
                } else if wp == VSYNC_VIEW as usize {
                    rustdows_common::vsync::ack(VSYNC_VIEW);
                    let (cw, ch) = client();
                    let (moving, need_hq, title_dirty) = APP.with_borrow_mut(|a| {
                        let dt = rustdows_common::vsync::frame_dt_secs(&mut a.anim_us);
                        let mut moving = false;
                        let mut title_dirty = false;
                        if let Some((px, py, u, v)) = a.zoom_anchor {
                            let m = a.zoom_sp.step(dt, rustdows_common::spring::SpringParams::SNAPPY);
                            let z_now = a.zoom_sp.value as f64;
                            a.zoom = Some(z_now);
                            if let Some(i) = a.img.as_ref() {
                                a.off = (px - u * z_now - (cw - i.w as f64 * z_now) / 2.0, py - v * z_now - (ch - i.h as f64 * z_now) / 2.0);
                            }
                            title_dirty = true;
                            if m {
                                moving = true;
                            } else {
                                a.zoom_anchor = None;
                            }
                        }
                        if a.vel.0.abs() > 8.0 || a.vel.1.abs() > 8.0 {
                            a.off.0 += a.vel.0 * dt as f64;
                            a.off.1 += a.vel.1 * dt as f64;
                            let keep = (1.0 - rustdows_common::vsync::exp_decay_factor(8.0, dt)) as f64;
                            a.vel = (a.vel.0 * keep, a.vel.1 * keep);
                            moving = true;
                        } else {
                            a.vel = (0.0, 0.0);
                        }
                        let sm = a.slide_sp.step(dt, rustdows_common::spring::SpringParams::SNAPPY);
                        let bm = a.bar_alpha.step(dt, rustdows_common::spring::SpringParams::SNAPPY);
                        moving |= sm | bm;
                        let need_hq = !moving && a.zoom.is_some_and(|z| z < 1.0) && !a.immediate_hq;
                        (moving, need_hq, title_dirty)
                    });
                    InvalidateRect(hwnd, null(), 0);
                    if title_dirty {
                        title(hwnd);
                    }
                    if !moving {
                        rustdows_common::vsync::cancel(VSYNC_VIEW);
                        if need_hq {
                            SetTimer(hwnd, TIMER_HQ, HQ_DELAY_MS, None);
                        }
                    }
                }
                0
            }
            WM_CLOSE => {
                rustdows_common::win_fx::animate_close(hwnd, 10, rustdows_common::win_fx::CloseAction::Destroy, VSYNC_FX);
                0
            }
            WM_LBUTTONDBLCLK => {
                cancel_hq(hwnd);
                APP.with_borrow_mut(|a| {
                    a.immediate_hq = a.zoom.is_some();
                    (a.zoom, a.off) = (a.zoom.is_none().then_some(1.0), (0.0, 0.0));
                });
                InvalidateRect(hwnd, null(), 0);
                title(hwnd);
                0
            }
            m if m == rustdows_common::shortcuts::msg() => {
                rustdows_common::shortcuts::reload();
                0
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                use rustdows_common::shortcuts::{MOD_CONTROL, current_mods, snapshot};
                let mods = current_mods();
                let vk = wp as u32;
                let mode = APP.with_borrow(|a| a.ed.active_mode());
                if vk == VK_ESCAPE as u32 && mods == 0 && mode != editor::EditorMode::View {
                    handle_bar_action(hwnd, toolbar::BarAction::CropCancel);
                    return 0;
                }
                if vk == VK_RETURN as u32 && mods == 0 && mode == editor::EditorMode::Crop {
                    handle_bar_action(hwnd, toolbar::BarAction::CropApply);
                    return 0;
                }
                if vk == VK_RETURN as u32 && mods == 0 && mode == editor::EditorMode::Markup {
                    handle_bar_action(hwnd, toolbar::BarAction::MarkupApply);
                    return 0;
                }
                if mods == MOD_CONTROL && vk == b'S' as u32 {
                    handle_bar_action(hwnd, toolbar::BarAction::Save);
                    return 0;
                }
                if mods == MOD_CONTROL && vk == b'C' as u32 {
                    handle_bar_action(hwnd, toolbar::BarAction::Copy);
                    return 0;
                }
                if mods == MOD_CONTROL && vk == b'Z' as u32 {
                    handle_bar_action(hwnd, toolbar::BarAction::Undo);
                    return 0;
                }
                if mods == 0 && vk == b'C' as u32 {
                    handle_bar_action(hwnd, toolbar::BarAction::Crop);
                    return 0;
                }
                if mods == 0 && vk == b'E' as u32 {
                    handle_bar_action(hwnd, toolbar::BarAction::Markup);
                    return 0;
                }
                if mods == 0 && vk == b'W' as u32 {
                    handle_bar_action(hwnd, toolbar::BarAction::Wallpaper);
                    return 0;
                }
                if let Some(act) = photo_key_action(&snapshot(), vk, mods) {
                    match act {
                        KeyAction::Close => { rustdows_common::win_fx::animate_close(hwnd, 10, rustdows_common::win_fx::CloseAction::Destroy, VSYNC_FX); }
                        KeyAction::Next => go(hwnd, |i, n| (i + 1).min(n.saturating_sub(1))),
                        KeyAction::Prev => go(hwnd, |i, _| i.saturating_sub(1)),
                        KeyAction::First => go(hwnd, |_, _| 0),
                        KeyAction::Last => go(hwnd, |_, n| n.saturating_sub(1)),
                        KeyAction::Delete => delete_current(hwnd),
                        KeyAction::ActualSize | KeyAction::Fit => {
                            let one = act == KeyAction::ActualSize;
                            cancel_hq(hwnd);
                            APP.with_borrow_mut(|a| {
                                a.immediate_hq = !one;
                                (a.zoom, a.off) = (if one { Some(1.0) } else { None }, (0.0, 0.0));
                            });
                            InvalidateRect(hwnd, null(), 0);
                            title(hwnd);
                        }
                        KeyAction::Rotate(cw) => {
                            // R: a quarter turn right (Shift: left); the view fits again
                            cancel_hq(hwnd);
                            APP.with_borrow_mut(|a| {
                                if let Some(i) = a.img.as_ref() {
                                    a.img = Some(Arc::new(decode::turned(i, cw)));
                                    a.img_gen = a.img_gen.wrapping_add(1);
                                    (a.zoom, a.off) = (None, (0.0, 0.0));
                                    a.small.clear();
                                    a.immediate_hq = true;
                                }
                            });
                            InvalidateRect(hwnd, null(), 0);
                            title(hwnd);
                        }
                    }
                }
                0
            }
            WM_DESTROY => {
                cancel_hq(hwnd);
                rustdows_common::vsync::cancel(VSYNC_VIEW);
                rustdows_common::win_fx::cancel(hwnd);
                rustdows_common::vsync::stop();
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn main() {
    unsafe {
        decode::com_init();
        let (mut token, mut input): (usize, windows_sys::Win32::Graphics::GdiPlus::GdiplusStartupInput) = (0, std::mem::zeroed());
        input.GdiplusVersion = 1;
        windows_sys::Win32::Graphics::GdiPlus::GdiplusStartup(&mut token, &input, null_mut());
        SetProcessDPIAware();
        let (inst, class) = (GetModuleHandleW(null()), wide("RustdowsPhoto"));
        let wc = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(proc), cbClsExtra: 0, cbWndExtra: 0, hInstance: inst, hIcon: null_mut(), hCursor: LoadCursorW(null_mut(), IDC_ARROW), hbrBackground: null_mut(), lpszMenuName: null(), lpszClassName: class.as_ptr() };
        RegisterClassW(&wc);
        let p = rustdows_common::place::centered(1280, 800);
        let hwnd = CreateWindowExW(0, class.as_ptr(), wide(rustdows_common::t!("Просмотр фото", "Photo viewer", ja: "フォト ビューアー", pt: "Visualizador de fotos", zh: "图片查看器", es: "Visor de fotos", de: "Fotoanzeige", fr: "Visionneuse de photos", tr: "Fotoğraf görüntüleyici", tw: "相片檢視器", uk: "Перегляд фото")).as_ptr(), WS_OVERLAPPEDWINDOW, p.x, p.y, p.w, p.h, null_mut(), null_mut(), inst, null());
        if hwnd.is_null() {
            if token != 0 { windows_sys::Win32::Graphics::GdiPlus::GdiplusShutdown(token); }
            return;
        }
        rustdows_common::icons::apply(hwnd, 1);
        frame::apply(hwnd);
        rustdows_common::win_fx::animate_open(hwnd, p.x, p.y, 12, VSYNC_FX);
        let mut edit_mode = false;
        let mut target: Option<PathBuf> = None;
        for arg in std::env::args_os().skip(1) {
            if arg == "--edit" {
                edit_mode = true;
            } else if target.is_none() {
                target = Some(PathBuf::from(arg));
            }
        }
        if edit_mode {
            APP.with_borrow_mut(|a| a.bar_alpha.snap(1.0));
        }
        if let Some(p) = target {
            open(hwnd, &p);
        }
        let mut m: MSG = std::mem::zeroed();
        while rustdows_common::msg::next(&mut m) {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        if token != 0 {
            windows_sys::Win32::Graphics::GdiPlus::GdiplusShutdown(token);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KeyAction { Close, Next, Prev, First, Last, Delete, ActualSize, Fit, Rotate(bool) }

/// Maps a key press in PhotoView to its action, keeping navigation alternatives free from other tools' shortcuts.
fn photo_key_action(table: &rustdows_common::shortcuts::Table, vk: u32, mods: u32) -> Option<KeyAction> {
    use rustdows_common::shortcuts::{ALL, Action, Tool};
    let is = |a: Action| table[a as usize].matches(mods, vk);
    if vk == VK_ESCAPE as u32 && mods == 0 {
        return Some(KeyAction::Close);
    }
    if is(Action::PhotoNext) { return Some(KeyAction::Next); }
    if is(Action::PhotoPrev) { return Some(KeyAction::Prev); }
    if is(Action::PhotoFirst) { return Some(KeyAction::First); }
    if is(Action::PhotoLast) { return Some(KeyAction::Last); }
    if is(Action::PhotoDelete) { return Some(KeyAction::Delete); }
    if is(Action::PhotoActualSize) { return Some(KeyAction::ActualSize); }
    if is(Action::PhotoFit) { return Some(KeyAction::Fit); }
    if is(Action::PhotoRotateCw) { return Some(KeyAction::Rotate(true)); }
    if is(Action::PhotoRotateCcw) { return Some(KeyAction::Rotate(false)); }
    let taken = |m: u32, k: u32| ALL.iter().any(|&a| a.tool() == Tool::PhotoView && table[a as usize].matches(m, k));
    if mods == 0 {
        return match vk as u16 {
            VK_SPACE | VK_NEXT if !taken(0, vk) => Some(KeyAction::Next),
            VK_BACK | VK_PRIOR if !taken(0, vk) => Some(KeyAction::Prev),
            k if k == b'0' as u16 && !taken(0, vk) => Some(KeyAction::Fit),
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdows_common::shortcuts::{defaults, Action, Shortcut};

    #[test]
    fn navigation_alternatives_ignore_other_tools_shortcuts() {
        let t = defaults();
        // Explorer uses Space and Backspace, WizTree uses Backspace — PhotoView alternatives still work
        assert_eq!(photo_key_action(&t, VK_SPACE as u32, 0), Some(KeyAction::Next));
        assert_eq!(photo_key_action(&t, VK_NEXT as u32, 0), Some(KeyAction::Next));
        assert_eq!(photo_key_action(&t, VK_BACK as u32, 0), Some(KeyAction::Prev));
        assert_eq!(photo_key_action(&t, VK_PRIOR as u32, 0), Some(KeyAction::Prev));
        assert_eq!(photo_key_action(&t, b'0' as u32, 0), Some(KeyAction::Fit));

        // Rebinding another tool to PgDn / PgUp / 0 does not disable PhotoView's keys
        let mut other = t;
        other[Action::ExplorerRefresh as usize] = Shortcut::new(0, VK_NEXT as u32);
        other[Action::DiskRefresh as usize] = Shortcut::new(0, VK_PRIOR as u32);
        other[Action::TaskmgrRefresh as usize] = Shortcut::new(0, b'0' as u32);
        assert_eq!(photo_key_action(&other, VK_NEXT as u32, 0), Some(KeyAction::Next));
        assert_eq!(photo_key_action(&other, VK_PRIOR as u32, 0), Some(KeyAction::Prev));
        assert_eq!(photo_key_action(&other, b'0' as u32, 0), Some(KeyAction::Fit));
    }

    #[test]
    fn photo_view_shortcuts_override_navigation_alternatives() {
        let mut t = defaults();
        t[Action::PhotoFit as usize] = Shortcut::new(0, VK_SPACE as u32);
        t[Action::PhotoDelete as usize] = Shortcut::new(0, VK_BACK as u32);
        assert_eq!(photo_key_action(&t, VK_SPACE as u32, 0), Some(KeyAction::Fit));
        assert_eq!(photo_key_action(&t, VK_BACK as u32, 0), Some(KeyAction::Delete));
    }

    #[test]
    fn r_and_shift_r_rotate_and_first_last_are_configurable() {
        let mut t = defaults();
        assert_eq!(photo_key_action(&t, 0x52, 0), Some(KeyAction::Rotate(true)));
        assert_eq!(photo_key_action(&t, 0x52, rustdows_common::shortcuts::MOD_SHIFT), Some(KeyAction::Rotate(false)));
        assert_eq!(photo_key_action(&t, VK_HOME as u32, 0), Some(KeyAction::First));
        assert_eq!(photo_key_action(&t, VK_END as u32, 0), Some(KeyAction::Last));

        t[Action::PhotoRotateCw as usize] = Shortcut::new(0, b'E' as u32);
        t[Action::PhotoRotateCcw as usize] = Shortcut::new(0, b'Q' as u32);
        t[Action::PhotoFirst as usize] = Shortcut::new(rustdows_common::shortcuts::MOD_CONTROL, VK_HOME as u32);
        t[Action::PhotoLast as usize] = Shortcut::new(rustdows_common::shortcuts::MOD_CONTROL, VK_END as u32);
        assert_eq!(photo_key_action(&t, b'E' as u32, 0), Some(KeyAction::Rotate(true)));
        assert_eq!(photo_key_action(&t, b'Q' as u32, 0), Some(KeyAction::Rotate(false)));
        assert_eq!(photo_key_action(&t, 0x52, 0), None);
        assert_eq!(photo_key_action(&t, VK_HOME as u32, rustdows_common::shortcuts::MOD_CONTROL), Some(KeyAction::First));
        assert_eq!(photo_key_action(&t, VK_END as u32, rustdows_common::shortcuts::MOD_CONTROL), Some(KeyAction::Last));
    }

    #[test]
    fn clip_blit_keeps_wide_image_and_high_zoom_within_gdi_stretch_limit() {
        let r = clip_blit(948, 572, 37535, 797, -20000.0, -150.0, 1.0925, 1.0925).expect("visible slice");
        assert!(r.dst_w < 32768 && r.dst_h < 32768 && r.src_w < 32768 && r.src_h < 32768);
        assert!(r.dst_x <= 0 && r.dst_x + r.dst_w >= 948);
        assert!(r.dst_y <= 0 && r.dst_y + r.dst_h >= 572);
        assert_eq!((r.src_x, r.src_w), (18306, 869));
        assert_eq!((r.src_y, r.src_h), (137, 524));
        assert_eq!(r.gdi_src_y(797), 797 - (137 + 524));

        // 4000x3000 at max zoom (32x) would be 128000x96000 unclipped
        let hi = clip_blit(1920, 1080, 4000, 3000, -60000.0, -40000.0, 32.0, 32.0).expect("visible slice");
        assert!(hi.dst_w < 32768 && hi.dst_h < 32768);
        assert!(hi.src_w <= 62 && hi.src_h <= 36);

        // panned completely outside the viewport
        assert_eq!(clip_blit(948, 572, 100, 100, -100.0, 0.0, 1.0, 1.0), None);
        assert_eq!(clip_blit(948, 572, 100, 100, 948.0, 0.0, 1.0, 1.0), None);
        assert_eq!(clip_blit(948, 572, 100, 100, 0.0, -100.0, 1.0, 1.0), None);
        assert_eq!(clip_blit(948, 572, 100, 100, 0.0, 572.0, 1.0, 1.0), None);
    }

    #[test]
    fn clip_blit_keeps_exact_one_to_one_size_across_zero() {
        let r = clip_blit(200, 200, 100, 100, -0.5, -0.5, 1.0, 1.0).expect("visible slice");
        assert_eq!(r.dst_w, r.src_w);
        assert_eq!(r.dst_h, r.src_h);
    }

    #[test]
    fn stretch_dibits_draws_clipped_wide_image_above_100_percent_and_keeps_top_down_order() {
        let make_target = |w: i32, h: i32| unsafe {
            let mem = CreateCompatibleDC(null_mut());
            assert!(!mem.is_null());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut core::ffi::c_void = null_mut();
            let bmp = CreateDIBSection(mem, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bmp.is_null() && !bits.is_null());
            let old = SelectObject(mem, bmp);
            let buf = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            (mem, bmp, old, buf)
        };
        let fill = |buf: &mut [u8], px: [u8; 4]| {
            for p in buf.chunks_exact_mut(4) {
                p.copy_from_slice(&px);
            }
        };
        let pixel = |buf: &[u8], w: i32, x: i32, y: i32| -> [u8; 3] {
            let o = ((y * w + x) * 4) as usize;
            [buf[o], buf[o + 1], buf[o + 2]]
        };
        let blit = |mem: HDC, cw: i32, ch: i32, sw: i32, sh: i32, px: &[u8], x: f64, y: f64, z: f64| unsafe {
            let r = clip_blit(cw, ch, sw, sh, x, y, z, z).expect("visible slice");
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sw,
                biHeight: -sh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            SetStretchBltMode(mem, COLORONCOLOR as _);
            SetBrushOrgEx(mem, 0, 0, null_mut());
            StretchDIBits(mem, r.dst_x, r.dst_y, r.dst_w, r.dst_h, r.src_x, r.gdi_src_y(sh), r.src_w, r.src_h, px.as_ptr() as _, &bi, DIB_RGB_COLORS, SRCCOPY);
        };

        // 37535x16 solid green at 109.25% (COLORONCOLOR blanks this unclipped)
        let (cw, ch) = (948, 572);
        let (mem, bmp, old, buf) = make_target(cw, ch);
        let wide_green = [0u8, 200, 0, 255].repeat(37535 * 16);
        for x in [-20000.0, -40000.0] {
            fill(buf, [0x33, 0x22, 0x11, 0xFF]);
            blit(mem, cw, ch, 37535, 16, &wide_green, x, 0.0, 1.0925);
            assert_eq!(pixel(buf, cw, 100, 8), [0, 200, 0], "green must draw at x={x}");
        }
        unsafe {
            SelectObject(mem, old);
            DeleteObject(bmp as _);
            DeleteDC(mem);
        }

        // 4-band top-down image (Red, Green, Blue, White) panned to y=-50 at 2x
        let (tw, th) = (200, 200);
        let (mem, bmp, old, buf) = make_target(tw, th);
        let mut bands = vec![0u8; 100 * 200 * 4];
        for yy in 0..200 {
            let color = match yy / 50 {
                0 => [0, 0, 255, 255],       // red
                1 => [0, 255, 0, 255],       // green
                2 => [255, 0, 0, 255],       // blue
                _ => [255, 255, 255, 255],   // white
            };
            for xx in 0..100 {
                let o = (yy * 100 + xx) * 4;
                bands[o..o + 4].copy_from_slice(&color);
            }
        }
        fill(buf, [0x33, 0x22, 0x11, 0xFF]);
        blit(mem, tw, th, 100, 200, &bands, 0.0, -50.0, 2.0);
        assert_eq!(pixel(buf, tw, 50, 25), [0, 0, 255], "top band should be red");
        assert_eq!(pixel(buf, tw, 50, 100), [0, 255, 0], "middle band should be green");
        assert_eq!(pixel(buf, tw, 50, 175), [255, 0, 0], "lower band should be blue");
        unsafe {
            SelectObject(mem, old);
            DeleteObject(bmp as _);
            DeleteDC(mem);
        }
    }

    #[test]
    fn wheel_zoom_stops_at_the_fitted_size() {
        assert_eq!(super::zoomed(0.5, 0.5, 0.4), 0.4);
        assert_eq!(super::zoomed(1.0, 0.5, 3.0), 1.0);
        assert_eq!(super::zoomed(8.0, 10.0, 0.4), 32.0);
    }

    #[test]
    fn wheel_zoom_factor_scales_with_delta() {
        assert!((wheel_zoom_factor(120) - 1.15).abs() < 1e-12);
        assert!((wheel_zoom_factor(-120) - 1.0 / 1.15).abs() < 1e-12);
        assert!((wheel_zoom_factor(0) - 1.0).abs() < 1e-12);
        // 4 fine scroll events of +30 equal one +120 notch
        assert!((wheel_zoom_factor(30).powi(4) - 1.15).abs() < 1e-12);
        assert!((wheel_zoom_factor(-30).powi(4) - 1.0 / 1.15).abs() < 1e-12);
    }

    #[test]
    fn nearest_sample_downsamples_wide_source_without_overflow() {
        let sw = 37535;
        let sh = 4;
        let mut src = vec![0u8; sw as usize * sh as usize * 4];
        for y in 0..sh as usize {
            for x in 0..sw as usize {
                let c = if x < sw as usize / 2 { [0u8, 200, 0, 255] } else { [200u8, 0, 0, 255] };
                let o = (y * sw as usize + x) * 4;
                src[o..o + 4].copy_from_slice(&c);
            }
        }
        let mut out = Vec::new();
        nearest_sample(&src, sw, 0, 0, sw, sh, 1280, 27, &mut out);
        assert_eq!(out.len(), 1280 * 27 * 4);
        assert_eq!(&out[..4], &[0, 200, 0, 255]);
        assert_eq!(&out[(1279 * 4)..(1280 * 4)], &[200, 0, 0, 255]);
    }
}
