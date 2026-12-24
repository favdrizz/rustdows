//! Pure crop/markup editing engine, WIC PNG/JPEG encoder, and clipboard helper for `photoview`.
use crate::decode;
use std::{
    mem::{size_of, zeroed},
    path::Path,
    ptr::{null, null_mut},
    sync::Arc,
};
use windows::{
    Win32::{Foundation::GENERIC_WRITE, Graphics::Imaging::*, System::Com::*},
    core::HSTRING,
};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::{
        Gdi::*,
        GdiPlus::{
            GdipCreateFromHDC, GdipCreatePen1, GdipDeleteGraphics, GdipDeletePen, GdipDrawLine,
            GdipSetPenEndCap, GdipSetPenStartCap, GdipSetSmoothingMode, GpGraphics, GpPen,
            LineCapRound, SmoothingModeAntiAlias, UnitPixel,
        },
    },
    System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
};
use rustdows_common::style::rgb;

/// 7 Apple Markup colors (Win32 COLORREF `0x00BBGGRR`).
pub const COLORS: [u32; 7] = [
    rgb(255, 69, 58),  // Red
    rgb(255, 159, 10), // Orange
    rgb(255, 214, 10), // Yellow
    rgb(48, 209, 88),  // Green
    rgb(10, 132, 255), // Blue
    rgb(255, 255, 255),
    rgb(28, 28, 30),
];

/// 3 stroke widths (in image/screen-relative pixels).
pub const WIDTHS: [f32; 3] = [3.0, 6.0, 11.0];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditorMode {
    View,
    Crop,
    Markup,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MarkupTool {
    #[default]
    Pen,
    Highlighter,
    Rect,
    Arrow,
    Blur,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Handle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CropDrag {
    New { ax: i32, ay: i32 },
    Move { start_x: i32, start_y: i32, orig: CropRect },
    Resize { handle: Handle, orig: CropRect },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CropRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl CropRect {
    pub fn from_corners(ax: i32, ay: i32, bx: i32, by: i32) -> Self {
        Self { left: ax.min(bx), top: ay.min(by), right: ax.max(bx), bottom: ay.max(by) }
    }
    pub fn w(self) -> i32 {
        (self.right - self.left).max(0)
    }
    pub fn h(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
    pub fn clamp(self, iw: i32, ih: i32) -> Self {
        let left = self.left.clamp(0, iw);
        let top = self.top.clamp(0, ih);
        let right = self.right.clamp(left, iw);
        let bottom = self.bottom.clamp(top, ih);
        Self { left, top, right, bottom }
    }
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn default_inset(iw: i32, ih: i32) -> Self {
        let dx = (iw / 10).max(0);
        let dy = (ih / 10).max(0);
        Self { left: dx, top: dy, right: (iw - dx).max(dx + 1).min(iw), bottom: (ih - dy).max(dy + 1).min(ih) }
    }
}

#[derive(Clone, Debug)]
pub enum MarkupStroke {
    Pen { pts: Vec<(f32, f32)>, color: u32, width: f32 },
    Highlighter { pts: Vec<(f32, f32)>, color: u32, width: f32 },
    Rect { a: (f32, f32), b: (f32, f32), color: u32, width: f32 },
    Arrow { a: (f32, f32), b: (f32, f32), color: u32, width: f32 },
    Blur { a: (f32, f32), b: (f32, f32) },
}

#[derive(Default)]
pub struct EditorState {
    pub mode: Option<EditorMode>,
    pub crop: Option<CropRect>,
    pub crop_drag: Option<CropDrag>,
    pub tool: MarkupTool,
    pub color_idx: u8,
    pub width_idx: u8,
    pub strokes: Vec<MarkupStroke>,
    pub redo_strokes: Vec<MarkupStroke>,
    pub active_stroke: Option<MarkupStroke>,
    pub undo_imgs: Vec<Arc<decode::Img>>,
    pub redo_imgs: Vec<Arc<decode::Img>>,
    pub dirty: bool,
}

impl EditorState {
    pub fn active_mode(&self) -> EditorMode {
        self.mode.unwrap_or(EditorMode::View)
    }
    pub fn color(&self) -> u32 {
        COLORS[self.color_idx as usize % COLORS.len()]
    }
    pub fn width(&self) -> f32 {
        WIDTHS[self.width_idx as usize % WIDTHS.len()]
    }
    pub fn reset_for_new_image(&mut self) {
        self.mode = Some(EditorMode::View);
        self.crop = None;
        self.crop_drag = None;
        self.strokes.clear();
        self.redo_strokes.clear();
        self.active_stroke = None;
        self.undo_imgs.clear();
        self.redo_imgs.clear();
        self.dirty = false;
    }
}

pub fn screen_to_img(px: f64, py: f64, img_x: f64, img_y: f64, z: f64) -> (f64, f64) {
    let z = z.max(0.0001);
    ((px - img_x) / z, (py - img_y) / z)
}

pub fn img_to_screen(ix: f64, iy: f64, img_x: f64, img_y: f64, z: f64) -> (f64, f64) {
    (img_x + ix * z, img_y + iy * z)
}

pub fn hit_crop_handle(screen_rect: [f64; 4], px: f64, py: f64, radius: f64) -> Option<Handle> {
    let [l, t, r, b] = screen_rect;
    let near = |a: f64, c: f64| (a - c).abs() <= radius;
    if px < l - radius || px > r + radius || py < t - radius || py > b + radius {
        return None;
    }
    match (near(px, l), near(px, r), near(py, t), near(py, b)) {
        (true, _, true, _) => Some(Handle::NW),
        (_, true, true, _) => Some(Handle::NE),
        (true, _, _, true) => Some(Handle::SW),
        (_, true, _, true) => Some(Handle::SE),
        (_, _, true, _) => Some(Handle::N),
        (_, _, _, true) => Some(Handle::S),
        (true, _, _, _) => Some(Handle::W),
        (_, true, _, _) => Some(Handle::E),
        _ => None,
    }
}

pub fn resize_crop(orig: CropRect, handle: Handle, ix: i32, iy: i32, iw: i32, ih: i32) -> CropRect {
    let (mut l, mut t, mut r, mut b) = (orig.left, orig.top, orig.right, orig.bottom);
    match handle {
        Handle::NW => { l = ix; t = iy; }
        Handle::N => { t = iy; }
        Handle::NE => { r = ix; t = iy; }
        Handle::E => { r = ix; }
        Handle::SE => { r = ix; b = iy; }
        Handle::S => { b = iy; }
        Handle::SW => { l = ix; b = iy; }
        Handle::W => { l = ix; }
    }
    CropRect::from_corners(l, t, r, b).clamp(iw, ih)
}

pub fn move_crop(orig: CropRect, start_x: i32, start_y: i32, ix: i32, iy: i32, iw: i32, ih: i32) -> CropRect {
    let (w, h) = (orig.w(), orig.h());
    let left = (orig.left + ix - start_x).clamp(0, (iw - w).max(0));
    let top = (orig.top + iy - start_y).clamp(0, (ih - h).max(0));
    CropRect { left, top, right: left + w, bottom: top + h }
}

/// Exact pixel-level BGRA crop clamped to `img` dimensions.
pub fn apply_crop(img: &decode::Img, r: CropRect) -> Option<decode::Img> {
    let c = r.clamp(img.w, img.h);
    let (rw, rh) = (c.w(), c.h());
    if rw < 2 || rh < 2 {
        return None;
    }
    let mut bgra = Vec::new();
    decode::crop_bgra(&img.bgra, img.w, c.left, c.top, rw, rh, &mut bgra);
    Some(decode::Img { w: rw, h: rh, bgra })
}

fn argb(color: u32, alpha: u8) -> u32 {
    ((alpha as u32) << 24) | ((color & 0xFF) << 16) | (color & 0xFF00) | ((color >> 16) & 0xFF)
}

pub fn arrow_wings(a: (f32, f32), b: (f32, f32), head_len: f32) -> [(f32, f32); 2] {
    let angle = (b.1 - a.1).atan2(b.0 - a.0);
    let spread = std::f32::consts::FRAC_PI_6;
    [
        (b.0 - head_len * (angle - spread).cos(), b.1 - head_len * (angle - spread).sin()),
        (b.0 - head_len * (angle + spread).cos(), b.1 - head_len * (angle + spread).sin()),
    ]
}

/// Draws a single `MarkupStroke` onto `dc` mapping image coordinates by `(ox, oy)` and `scale`.
///
/// # Safety
/// `dc` must be a valid GDI device context; `src_dc` must hold the unblurred image bitmap when drawing `Blur`.
pub unsafe fn draw_stroke_dc(dc: HDC, src_dc: Option<HDC>, stroke: &MarkupStroke, ox: f32, oy: f32, scale: f32) {
    let tx = |x: f32| ox + x * scale;
    let ty = |y: f32| oy + y * scale;
    unsafe {
        match stroke {
            MarkupStroke::Blur { a, b } => {
                let Some(src) = src_dc else { return };
                let (x0, y0) = (tx(a.0.min(b.0)).round() as i32, ty(a.1.min(b.1)).round() as i32);
                let (x1, y1) = (tx(a.0.max(b.0)).round() as i32, ty(a.1.max(b.1)).round() as i32);
                let (rw, rh) = (x1 - x0, y1 - y0);
                if rw < 6 || rh < 6 {
                    return;
                }
                let block = (10.0 * scale.max(0.5)).round().max(6.0) as i32;
                let (sw, sh) = ((rw / block).max(1), (rh / block).max(1));
                let tiny_dc = CreateCompatibleDC(dc);
                let tiny_bmp = CreateCompatibleBitmap(dc, sw, sh);
                if !tiny_dc.is_null() && !tiny_bmp.is_null() {
                    let old = SelectObject(tiny_dc, tiny_bmp);
                    SetStretchBltMode(tiny_dc, COLORONCOLOR);
                    StretchBlt(tiny_dc, 0, 0, sw, sh, src, x0, y0, rw, rh, SRCCOPY);
                    SetStretchBltMode(dc, COLORONCOLOR);
                    StretchBlt(dc, x0, y0, rw, rh, tiny_dc, 0, 0, sw, sh, SRCCOPY);
                    SelectObject(tiny_dc, old);
                }
                if !tiny_bmp.is_null() { DeleteObject(tiny_bmp); }
                if !tiny_dc.is_null() { DeleteDC(tiny_dc); }
            }
            MarkupStroke::Pen { pts, color, width } => {
                let mut g: *mut GpGraphics = null_mut();
                if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() { return; }
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                let mut pen: *mut GpPen = null_mut();
                if GdipCreatePen1(argb(*color, 255), (*width * scale).max(1.5), UnitPixel, &mut pen) == 0 && !pen.is_null() {
                    GdipSetPenStartCap(pen, LineCapRound);
                    GdipSetPenEndCap(pen, LineCapRound);
                    for seg in pts.windows(2) {
                        GdipDrawLine(g, pen, tx(seg[0].0), ty(seg[0].1), tx(seg[1].0), ty(seg[1].1));
                    }
                    GdipDeletePen(pen);
                }
                GdipDeleteGraphics(g);
            }
            MarkupStroke::Highlighter { pts, color, width } => {
                let mut g: *mut GpGraphics = null_mut();
                if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() { return; }
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                let mut pen: *mut GpPen = null_mut();
                if GdipCreatePen1(argb(*color, 108), (*width * 3.0 * scale).max(8.0), UnitPixel, &mut pen) == 0 && !pen.is_null() {
                    GdipSetPenStartCap(pen, LineCapRound);
                    GdipSetPenEndCap(pen, LineCapRound);
                    for seg in pts.windows(2) {
                        GdipDrawLine(g, pen, tx(seg[0].0), ty(seg[0].1), tx(seg[1].0), ty(seg[1].1));
                    }
                    GdipDeletePen(pen);
                }
                GdipDeleteGraphics(g);
            }
            MarkupStroke::Rect { a, b, color, width } => {
                let mut g: *mut GpGraphics = null_mut();
                if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() { return; }
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                let mut pen: *mut GpPen = null_mut();
                if GdipCreatePen1(argb(*color, 255), (*width * scale).max(1.5), UnitPixel, &mut pen) == 0 && !pen.is_null() {
                    let (l, t, rr, bb) = (tx(a.0.min(b.0)), ty(a.1.min(b.1)), tx(a.0.max(b.0)), ty(a.1.max(b.1)));
                    GdipDrawLine(g, pen, l, t, rr, t);
                    GdipDrawLine(g, pen, rr, t, rr, bb);
                    GdipDrawLine(g, pen, rr, bb, l, bb);
                    GdipDrawLine(g, pen, l, bb, l, t);
                    GdipDeletePen(pen);
                }
                GdipDeleteGraphics(g);
            }
            MarkupStroke::Arrow { a, b, color, width } => {
                let mut g: *mut GpGraphics = null_mut();
                if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() { return; }
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                let mut pen: *mut GpPen = null_mut();
                if GdipCreatePen1(argb(*color, 255), (*width * scale).max(1.5), UnitPixel, &mut pen) == 0 && !pen.is_null() {
                    GdipSetPenStartCap(pen, LineCapRound);
                    GdipSetPenEndCap(pen, LineCapRound);
                    let (ax, ay, bx, by) = (tx(a.0), ty(a.1), tx(b.0), ty(b.1));
                    GdipDrawLine(g, pen, ax, ay, bx, by);
                    let [w1, w2] = arrow_wings((ax, ay), (bx, by), (12.0 + *width * 1.6) * scale.max(0.5));
                    GdipDrawLine(g, pen, bx, by, w1.0, w1.1);
                    GdipDrawLine(g, pen, bx, by, w2.0, w2.1);
                    GdipDeletePen(pen);
                }
                GdipDeleteGraphics(g);
            }
        }
    }
}

/// Flattens `strokes` onto a copy of `img` in image-pixel coordinates.
pub fn bake_strokes(img: &decode::Img, strokes: &[MarkupStroke]) -> decode::Img {
    if strokes.is_empty() || img.w <= 0 || img.h <= 0 {
        return decode::Img { w: img.w, h: img.h, bgra: img.bgra.clone() };
    }
    unsafe {
        let scr = GetDC(null_mut());
        let dc = CreateCompatibleDC(scr);
        let src_dc = CreateCompatibleDC(scr);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img.w,
            biHeight: -img.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };
        let mut dst_bits = null_mut();
        let mut src_bits = null_mut();
        let dst_bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut dst_bits, null_mut(), 0);
        let src_bmp = CreateDIBSection(src_dc, &bi, DIB_RGB_COLORS, &mut src_bits, null_mut(), 0);
        let len = (img.w as usize) * (img.h as usize) * 4;
        let out = if !dc.is_null() && !src_dc.is_null() && !dst_bmp.is_null() && !src_bmp.is_null() && !dst_bits.is_null() && !src_bits.is_null() {
            std::ptr::copy_nonoverlapping(img.bgra.as_ptr(), dst_bits as *mut u8, len);
            std::ptr::copy_nonoverlapping(img.bgra.as_ptr(), src_bits as *mut u8, len);
            let old_d = SelectObject(dc, dst_bmp);
            let old_s = SelectObject(src_dc, src_bmp);
            for st in strokes {
                draw_stroke_dc(dc, Some(src_dc), st, 0.0, 0.0, 1.0);
            }
            GdiFlush();
            let mut bgra = std::slice::from_raw_parts(dst_bits as *const u8, len).to_vec();
            for p in bgra.chunks_exact_mut(4) {
                p[3] = 255;
            }
            SelectObject(dc, old_d);
            SelectObject(src_dc, old_s);
            decode::Img { w: img.w, h: img.h, bgra }
        } else {
            decode::Img { w: img.w, h: img.h, bgra: img.bgra.clone() }
        };
        if !dst_bmp.is_null() { DeleteObject(dst_bmp); }
        if !src_bmp.is_null() { DeleteObject(src_bmp); }
        if !dc.is_null() { DeleteDC(dc); }
        if !src_dc.is_null() { DeleteDC(src_dc); }
        ReleaseDC(null_mut(), scr);
        out
    }
}

/// Saves `img` as PNG or JPEG (based on extension; defaults to PNG) atomically via WIC.
pub fn save_image(path: &Path, img: &decode::Img) -> Result<(), String> {
    if img.w <= 0 || img.h <= 0 {
        return Err("empty image".into());
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let is_jpg = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    let tmp = path.with_extension(if is_jpg { "jpg.tmp" } else { "png.tmp" });
    let _ = std::fs::remove_file(&tmp);
    let container = if is_jpg { GUID_ContainerFormatJpeg } else { GUID_ContainerFormatPng };
    let res = unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let stream = f.CreateStream().map_err(|e| e.to_string())?;
        stream.InitializeFromFilename(&HSTRING::from(tmp.to_string_lossy().as_ref()), GENERIC_WRITE.0).map_err(|e| e.to_string())?;
        let enc = f.CreateEncoder(&container, null()).map_err(|e| e.to_string())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache).map_err(|e| e.to_string())?;
        let mut frame_opt = None;
        enc.CreateNewFrame(&mut frame_opt, null_mut()).map_err(|e| e.to_string())?;
        let frame = frame_opt.ok_or_else(|| "no encoder frame".to_string())?;
        frame.Initialize(None).map_err(|e| e.to_string())?;
        frame.SetSize(img.w as u32, img.h as u32).map_err(|e| e.to_string())?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt).map_err(|e| e.to_string())?;
        let stride = img.w as u32 * 4;
        frame.WritePixels(img.h as u32, stride, &img.bgra).map_err(|e| e.to_string())?;
        frame.Commit().map_err(|e| e.to_string())?;
        enc.Commit().map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    };
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::copy(&tmp, path).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

/// Copies `img` to the Windows clipboard as `CF_BITMAP`.
///
/// # Safety
/// `hwnd` must be a valid window handle owned by the calling thread.
pub unsafe fn copy_image_to_clipboard(hwnd: HWND, img: &decode::Img) -> bool {
    if img.w <= 0 || img.h <= 0 {
        return false;
    }
    unsafe {
        let scr = GetDC(null_mut());
        let dc = CreateCompatibleDC(scr);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img.w,
            biHeight: -img.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };
        let mut bits = null_mut();
        let dib = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut ok = false;
        if !dib.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(img.bgra.as_ptr(), bits as *mut u8, (img.w as usize) * (img.h as usize) * 4);
            GdiFlush();
            let old = SelectObject(dc, dib);
            let bmp = CreateCompatibleBitmap(scr, img.w, img.h);
            let mem = CreateCompatibleDC(scr);
            if !bmp.is_null() && !mem.is_null() {
                let om = SelectObject(mem, bmp);
                BitBlt(mem, 0, 0, img.w, img.h, dc, 0, 0, SRCCOPY);
                SelectObject(mem, om);
                if OpenClipboard(hwnd) != 0 {
                    EmptyClipboard();
                    ok = !SetClipboardData(2, bmp as _).is_null();
                    CloseClipboard();
                }
                if !ok {
                    DeleteObject(bmp);
                }
            }
            if !mem.is_null() { DeleteDC(mem); }
            SelectObject(dc, old);
        }
        if !dib.is_null() { DeleteObject(dib); }
        if !dc.is_null() { DeleteDC(dc); }
        ReleaseDC(null_mut(), scr);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_rect_clamps_and_slices_exact_pixels() {
        let (w, h) = (4, 4);
        let mut bgra = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(&[x as u8 * 10, y as u8 * 10, 0, 255]);
            }
        }
        let img = decode::Img { w: w as i32, h: h as i32, bgra };
        let c = CropRect { left: 1, top: 2, right: 99, bottom: 99 };
        let out = apply_crop(&img, c).unwrap();
        assert_eq!((out.w, out.h), (3, 2));
        assert_eq!(&out.bgra[0..4], &[10, 20, 0, 255]);
        assert_eq!(&out.bgra[out.bgra.len() - 4..], &[30, 30, 0, 255]);
    }

    #[test]
    fn bake_strokes_draws_visible_pixels() {
        use windows_sys::Win32::Graphics::GdiPlus::{GdiplusShutdown, GdiplusStartup, GdiplusStartupInput};
        let mut token = 0usize;
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..unsafe { zeroed() } };
        let status = unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
        assert_eq!(status, 0);
        let img = decode::Img { w: 40, h: 40, bgra: [20u8, 20, 20, 255].repeat(40 * 40) };
        let strokes = vec![MarkupStroke::Rect { a: (5.0, 5.0), b: (35.0, 35.0), color: rgb(255, 69, 58), width: 3.0 }];
        let baked = bake_strokes(&img, &strokes);
        unsafe { GdiplusShutdown(token) };
        assert_ne!(baked.bgra, img.bgra);
    }

    #[test]
    fn save_png_roundtrips_through_wic() {
        decode::com_init();
        let img = decode::Img { w: 8, h: 4, bgra: [10u8, 80, 220, 255].repeat(8 * 4) };
        let path = std::env::temp_dir().join(format!("photoview-ed-test-{}.png", std::process::id()));
        save_image(&path, &img).unwrap();
        let reloaded = decode::decode(&path.to_string_lossy(), [0, 0, 0]).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!((reloaded.w, reloaded.h), (8, 4));
        assert_eq!(&reloaded.bgra[0..4], &[10, 80, 220, 255]);
    }
}
