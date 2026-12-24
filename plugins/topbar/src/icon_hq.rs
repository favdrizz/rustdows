//! Supersampled premultiplied Lanczos-2 icon pipeline with cached 1:1 `AlphaBlend` blits.
//!
//! Replaces GDI `DrawIconEx` (nearest-like resampling) and `mac.rs`'s `NearestNeighbor` fast path
//! so colourful app logos (`Brave`, `Steam`, `Riot`, `VALORANT`, etc.) stay sharp with clean
//! anti-aliased edges and zero dark/white premultiplication halos.

use std::{
    cell::RefCell,
    collections::HashMap,
    f32::consts::PI,
    mem::{size_of, zeroed},
    ptr::null_mut,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush,
    GetDC, GetDIBits, GetObjectW, HBITMAP, HDC, ReleaseDC, SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, HICON, ICONINFO};

const MAX_CACHE_ENTRIES: usize = 512;

/// Recommended shell/resource extraction size for a logical/physical target icon size.
/// Requests 3× supersampling clamped to `[64, 256]` so Lanczos-2 has high-resolution detail.
pub(crate) fn source_load_px(target_px: i32) -> i32 {
    (target_px.max(1) * 3).clamp(64, 256)
}

/// Applies a legacy 1-bit icon mask when the colour bitmap carries no alpha channel at all.
/// Leaves an all-zero bitmap paired with an all-zero mask completely transparent (#1033).
pub(crate) fn apply_legacy_mask(px: &mut [u8], mask: &[u8]) {
    if px.iter().all(|&b| b == 0) && mask.iter().all(|&b| b == 0) {
        return;
    }
    for (p, m) in px.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
        // Mask pixel is black (0) where opaque and white (255) where transparent.
        p[3] = if m[0] < 128 { 255 } else { 0 };
        if p[3] == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        }
    }
}

/// Converts straight BGRA bytes to premultiplied BGRA in place.
pub(crate) fn premultiply_bgra(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else {
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
        }
    }
}

/// Detects whether a 32bpp BGRA buffer is likely already premultiplied (e.g. from `IShellItemImageFactory`).
/// A buffer is definitely straight if any pixel has a colour channel strictly greater than its alpha.
/// If any semi-transparent pixel exists and every channel satisfies `c <= a`, treat it as premultiplied.
pub(crate) fn looks_premultiplied(px: &[u8]) -> bool {
    let mut has_semi = false;
    for p in px.chunks_exact(4) {
        let a = p[3];
        if a == 0 {
            if p[0] > 0 || p[1] > 0 || p[2] > 0 {
                return false;
            }
        } else if a < 255 {
            if p[0] > a || p[1] > a || p[2] > a {
                return false;
            }
            has_semi = true;
        }
    }
    has_semi
}

/// Darkens a premultiplied BGRA buffer by `dark` (`0.0..=1.0`), preserving alpha.
pub(crate) fn dim_premul_bgra(px: &mut [u8], dark: f32) {
    let k = (1.0 - 0.45 * dark.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if (k - 1.0).abs() < 0.005 {
        return;
    }
    for p in px.chunks_exact_mut(4) {
        let a = p[3];
        p[0] = ((p[0] as f32 * k).round() as u8).min(a);
        p[1] = ((p[1] as f32 * k).round() as u8).min(a);
        p[2] = ((p[2] as f32 * k).round() as u8).min(a);
    }
}

fn lanczos2(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax >= 2.0 {
        0.0
    } else {
        let pix = PI * ax;
        let pix2 = pix * 0.5;
        (pix.sin() / pix) * (pix2.sin() / pix2)
    }
}

struct Tap {
    start: usize,
    weights: Vec<f32>,
}

fn build_taps(src_len: usize, dst_len: usize) -> Vec<Tap> {
    let ratio = src_len as f32 / dst_len as f32;
    let scale = ratio.max(1.0); // enlarge filter support when downsampling to prevent aliasing
    let support = 2.0 * scale;
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let left = (center - support).floor().max(0.0) as isize;
        let right = (center + support).ceil().min((src_len - 1) as f32) as isize;
        let mut weights = Vec::with_capacity((right - left + 1).max(1) as usize);
        let mut sum = 0.0f32;
        for s in left..=right {
            let w = lanczos2((s as f32 - center) / scale);
            weights.push(w);
            sum += w;
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for w in &mut weights {
                *w *= inv;
            }
        }
        taps.push(Tap { start: left as usize, weights });
    }
    taps
}

/// Resamples premultiplied BGRA pixels from `(sw, sh)` to `(dw, dh)` with a separable 2-pass Lanczos-2 filter.
/// Clamps output channels to `0..=a` so premultiplied alpha invariants hold with zero halo or ringing overflow.
pub(crate) fn downsample_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh * 4 {
        return Vec::new();
    }
    if sw == dw && sh == dh {
        return src[..sw * sh * 4].to_vec();
    }
    let xtaps = build_taps(sw, dw);
    let ytaps = build_taps(sh, dh);
    // Horizontal pass into floating-point premultiplied buffer (dw * sh * 4).
    let mut mid = vec![0.0f32; dw * sh * 4];
    for y in 0..sh {
        let srow = &src[y * sw * 4..(y + 1) * sw * 4];
        let mrow = &mut mid[y * dw * 4..(y + 1) * dw * 4];
        for (dx, tap) in xtaps.iter().enumerate() {
            let (mut b, mut g, mut r, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for (k, &w) in tap.weights.iter().enumerate() {
                let si = (tap.start + k) * 4;
                b += srow[si] as f32 * w;
                g += srow[si + 1] as f32 * w;
                r += srow[si + 2] as f32 * w;
                a += srow[si + 3] as f32 * w;
            }
            let mi = dx * 4;
            mrow[mi] = b;
            mrow[mi + 1] = g;
            mrow[mi + 2] = r;
            mrow[mi + 3] = a;
        }
    }
    // Vertical pass into clamped premultiplied BGRA bytes (dw * dh * 4).
    let mut out = vec![0u8; dw * dh * 4];
    for (dy, tap) in ytaps.iter().enumerate() {
        let orow = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        for dx in 0..dw {
            let (mut b, mut g, mut r, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for (k, &w) in tap.weights.iter().enumerate() {
                let mi = ((tap.start + k) * dw + dx) * 4;
                b += mid[mi] * w;
                g += mid[mi + 1] * w;
                r += mid[mi + 2] * w;
                a += mid[mi + 3] * w;
            }
            let ab = a.round().clamp(0.0, 255.0) as u8;
            let oi = dx * 4;
            if ab == 0 {
                orow[oi] = 0;
                orow[oi + 1] = 0;
                orow[oi + 2] = 0;
                orow[oi + 3] = 0;
            } else {
                let af = ab as f32;
                orow[oi] = b.round().clamp(0.0, af) as u8;
                orow[oi + 1] = g.round().clamp(0.0, af) as u8;
                orow[oi + 2] = r.round().clamp(0.0, af) as u8;
                orow[oi + 3] = ab;
            }
        }
    }
    out
}

/// Reads an `HICON` into a top-down premultiplied 32bpp BGRA buffer `(pixels, width, height)`.
pub(crate) unsafe fn extract_icon_bgra(icon: HICON) -> Option<(Vec<u8>, u32, u32)> {
    if icon.is_null() {
        return None;
    }
    let mut ii: ICONINFO = zeroed();
    if GetIconInfo(icon, &mut ii) == 0 {
        return None;
    }
    let mut bm: BITMAP = zeroed();
    let src = if ii.hbmColor.is_null() { ii.hbmMask } else { ii.hbmColor };
    GetObjectW(src, size_of::<BITMAP>() as i32, &mut bm as *mut _ as *mut _);
    let (w, h) = (bm.bmWidth, if ii.hbmColor.is_null() { bm.bmHeight / 2 } else { bm.bmHeight });
    let mut result = None;
    if w > 0 && h > 0 && !ii.hbmColor.is_null() {
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..zeroed()
        };
        let mut px = vec![0u8; (w as usize) * (h as usize) * 4];
        let dc = GetDC(null_mut());
        if !dc.is_null() {
            let got = GetDIBits(dc, ii.hbmColor, 0, h as u32, px.as_mut_ptr() as *mut _, &mut bi, DIB_RGB_COLORS);
            if got > 0 {
                if !px.chunks_exact(4).any(|p| p[3] != 0) {
                    let mut mask = vec![0u8; px.len()];
                    if !ii.hbmMask.is_null() {
                        GetDIBits(dc, ii.hbmMask, 0, h as u32, mask.as_mut_ptr() as *mut _, &mut bi, DIB_RGB_COLORS);
                    }
                    apply_legacy_mask(&mut px, &mask);
                } else if !looks_premultiplied(&px) {
                    premultiply_bgra(&mut px);
                }
                result = Some((px, w as u32, h as u32));
            }
            ReleaseDC(null_mut(), dc);
        }
    }
    if !ii.hbmColor.is_null() {
        DeleteObject(ii.hbmColor);
    }
    if !ii.hbmMask.is_null() {
        DeleteObject(ii.hbmMask);
    }
    result
}

struct CachedDib {
    dc: HDC,
    bmp: HBITMAP,
    old: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
    w: i32,
    h: i32,
}

impl Drop for CachedDib {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                if !self.old.is_null() {
                    SelectObject(self.dc, self.old);
                }
                DeleteDC(self.dc);
            }
            if !self.bmp.is_null() {
                DeleteObject(self.bmp);
            }
        }
    }
}

impl CachedDib {
    unsafe fn from_premul(px: &[u8], w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 || px.len() < (w as usize) * (h as usize) * 4 {
            return None;
        }
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..zeroed()
        };
        let mut bits = null_mut();
        let bmp = CreateDIBSection(screen, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        ReleaseDC(null_mut(), screen);
        if dc.is_null() || bmp.is_null() || bits.is_null() {
            if !bmp.is_null() { DeleteObject(bmp); }
            if !dc.is_null() { DeleteDC(dc); }
            return None;
        }
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, (w as usize) * (h as usize) * 4);
        GdiFlush();
        let old = SelectObject(dc, bmp);
        Some(Self { dc, bmp, old, w, h })
    }

    unsafe fn blit(&self, dst: HDC, x: i32, y: i32, size: i32) -> bool {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        AlphaBlend(dst, x, y, size, size, self.dc, 0, 0, self.w, self.h, blend) != 0
    }
}

struct ScratchDib {
    dc: HDC,
    bmp: HBITMAP,
    old: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
    bits: *mut u8,
    cap_w: i32,
    cap_h: i32,
    buf: Vec<u8>,
}

impl ScratchDib {
    const fn empty() -> Self {
        Self { dc: null_mut(), bmp: null_mut(), old: null_mut(), bits: null_mut(), cap_w: 0, cap_h: 0, buf: Vec::new() }
    }

    unsafe fn ensure(&mut self, w: i32, h: i32) -> bool {
        if !self.dc.is_null() && !self.bmp.is_null() && self.cap_w >= w && self.cap_h >= h {
            return true;
        }
        if !self.dc.is_null() {
            if !self.old.is_null() { SelectObject(self.dc, self.old); }
            DeleteDC(self.dc);
            self.dc = null_mut();
            self.old = null_mut();
        }
        if !self.bmp.is_null() {
            DeleteObject(self.bmp);
            self.bmp = null_mut();
        }
        let cw = w.max(96);
        let ch = h.max(96);
        let screen = GetDC(null_mut());
        if screen.is_null() { return false; }
        let dc = CreateCompatibleDC(screen);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: cw,
            biHeight: -ch,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..zeroed()
        };
        let mut bits = null_mut();
        let bmp = CreateDIBSection(screen, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        ReleaseDC(null_mut(), screen);
        if dc.is_null() || bmp.is_null() || bits.is_null() {
            if !bmp.is_null() { DeleteObject(bmp); }
            if !dc.is_null() { DeleteDC(dc); }
            return false;
        }
        self.old = SelectObject(dc, bmp);
        self.dc = dc;
        self.bmp = bmp;
        self.bits = bits as *mut u8;
        self.cap_w = cw;
        self.cap_h = ch;
        true
    }
}

impl Drop for ScratchDib {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                if !self.old.is_null() { SelectObject(self.dc, self.old); }
                DeleteDC(self.dc);
            }
            if !self.bmp.is_null() { DeleteObject(self.bmp); }
        }
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<(usize, i32, u64), CachedDib>> = RefCell::new(HashMap::new());
    static MASTER_CACHE: RefCell<HashMap<(usize, u64), (Vec<u8>, u32, u32)>> = RefCell::new(HashMap::new());
    static SCRATCH: RefCell<ScratchDib> = const { RefCell::new(ScratchDib::empty()) };
}

/// Fast zero-allocation premultiplied 4-tap bilinear resampler used during continuous high-Hz zoom
/// and window close snapshots. Clamps colour channels to `0..=alpha` so zero halos appear.
pub(crate) fn bilinear_premul_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, dst: &mut [u8]) {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh * 4 || dst.len() < dw * dh * 4 {
        return;
    }
    if sw == dw && sh == dh {
        dst[..dw * dh * 4].copy_from_slice(&src[..dw * dh * 4]);
        return;
    }
    let rx = sw as f32 / dw as f32;
    let ry = sh as f32 / dh as f32;
    let max_x = (sw - 1) as f32;
    let max_y = (sh - 1) as f32;
    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * ry - 0.5).clamp(0.0, max_y);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        let wy0 = 1.0 - wy;
        let r0 = &src[y0 * sw * 4..(y0 + 1) * sw * 4];
        let r1 = &src[y1 * sw * 4..(y1 + 1) * sw * 4];
        let out_row = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];
        for dx in 0..dw {
            let fx = ((dx as f32 + 0.5) * rx - 0.5).clamp(0.0, max_x);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f32;
            let w00 = (1.0 - wx) * wy0;
            let w10 = wx * wy0;
            let w01 = (1.0 - wx) * wy;
            let w11 = wx * wy;
            let (i0, i1) = (x0 * 4, x1 * 4);
            let a = r0[i0 + 3] as f32 * w00 + r0[i1 + 3] as f32 * w10 + r1[i0 + 3] as f32 * w01 + r1[i1 + 3] as f32 * w11;
            let ab = a.round().clamp(0.0, 255.0) as u8;
            let oi = dx * 4;
            if ab == 0 {
                out_row[oi] = 0;
                out_row[oi + 1] = 0;
                out_row[oi + 2] = 0;
                out_row[oi + 3] = 0;
            } else {
                let af = ab as f32;
                for c in 0..3 {
                    let v = r0[i0 + c] as f32 * w00 + r0[i1 + c] as f32 * w10 + r1[i0 + c] as f32 * w01 + r1[i1 + c] as f32 * w11;
                    out_row[oi + c] = v.round().clamp(0.0, af) as u8;
                }
                out_row[oi + 3] = ab;
            }
        }
    }
}

fn master_key(icon: HICON, contrast: Option<(u32, u32)>) -> (usize, u64) {
    let c_key = match contrast {
        Some((bg, text)) => (1u64 << 63) | ((bg as u64 & 0x00FF_FFFF) << 24) | (text as u64 & 0x00FF_FFFF),
        None => 0,
    };
    (icon as usize, c_key)
}

unsafe fn build_dib(icon: HICON, size: i32, dark: f32, contrast: Option<(u32, u32)>) -> Option<CachedDib> {
    let (src, sw, sh) = extract_icon_bgra(icon)?;
    let mut px = downsample_bgra(&src, sw, sh, size as u32, size as u32);
    if px.is_empty() {
        return None;
    }
    if let Some((bg, text)) = contrast {
        let words = std::slice::from_raw_parts_mut(px.as_mut_ptr() as *mut u32, (size * size) as usize);
        crate::icon_contrast::adapt_pixels(words, bg, text);
    }
    if dark > 0.01 {
        dim_premul_bgra(&mut px, dark);
    }
    CachedDib::from_premul(&px, size, size)
}

fn cache_key(icon: HICON, size: i32, dark: f32, contrast: Option<(u32, u32)>) -> (usize, i32, u64) {
    let d_q = (dark.clamp(0.0, 1.0) * 64.0).round() as u64;
    let c_key = match contrast {
        Some((bg, text)) => (1u64 << 63) | ((bg as u64 & 0x00FF_FFFF) << 24) | (text as u64 & 0x00FF_FFFF),
        None => 0,
    };
    (icon as usize, size, c_key ^ (d_q << 48))
}

/// Clears all cached supersampled icon DIBs (call on icon reload, theme/DPI changes, or handle churn).
pub(crate) fn clear_cache() {
    CACHE.with_borrow_mut(|m| m.clear());
    MASTER_CACHE.with_borrow_mut(|m| m.clear());
}

/// Two-tier sharp icon drawing for continuous dock/taskbar magnification:
/// - At rest (`settled` and near-integer size): uses the exact cached Lanczos-2 `CachedDib`.
/// - While zooming continuously: resamples from `MASTER_CACHE` into a single reused scratch DIB
///   via zero-alloc premultiplied bilinear filtering (~8 µs per icon, zero cache churn).
pub(crate) unsafe fn draw_scaled(
    dc: HDC,
    icon: HICON,
    cx: f32,
    cy: f32,
    size_f: f32,
    dark: f32,
    contrast: Option<(u32, u32)>,
    settled: bool,
) -> bool {
    if icon.is_null() || size_f <= 1.0 {
        return false;
    }
    let sz = size_f.round().max(1.0) as i32;
    let x = (cx - sz as f32 * 0.5).round() as i32;
    let y = (cy - sz as f32 * 0.5).round() as i32;
    if settled && (size_f - sz as f32).abs() < 0.03 {
        return draw(dc, icon, x, y, sz, dark, contrast);
    }
    let mkey = master_key(icon, contrast);
    let have = MASTER_CACHE.with_borrow(|m| m.contains_key(&mkey));
    if !have {
        if let Some((mut px, sw, sh)) = extract_icon_bgra(icon) {
            if let Some((bg, text)) = contrast {
                let words = std::slice::from_raw_parts_mut(px.as_mut_ptr() as *mut u32, (sw * sh) as usize);
                crate::icon_contrast::adapt_pixels(words, bg, text);
            }
            MASTER_CACHE.with_borrow_mut(|m| {
                if m.len() >= MAX_CACHE_ENTRIES {
                    m.clear();
                }
                m.insert(mkey, (px, sw, sh));
            });
        } else {
            return draw(dc, icon, x, y, sz, dark, contrast);
        }
    }
    MASTER_CACHE.with_borrow(|m| {
        let Some((src, sw, sh)) = m.get(&mkey) else { return false };
        SCRATCH.with_borrow_mut(|sc| {
            if !sc.ensure(sz, sz) {
                return false;
            }
            let need = (sz as usize) * (sz as usize) * 4;
            if sc.buf.len() < need {
                sc.buf.resize(need, 0);
            }
            bilinear_premul_bgra(src, *sw, *sh, sz as u32, sz as u32, &mut sc.buf[..need]);
            if dark > 0.01 {
                dim_premul_bgra(&mut sc.buf[..need], dark);
            }
            for row in 0..sz as usize {
                std::ptr::copy_nonoverlapping(
                    sc.buf.as_ptr().add(row * (sz as usize) * 4),
                    sc.bits.add(row * (sc.cap_w as usize) * 4),
                    (sz as usize) * 4,
                );
            }
            GdiFlush();
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            AlphaBlend(dc, x, y, sz, sz, sc.dc, 0, 0, sz, sz, blend) != 0
        })
    })
}

/// Draws `icon` at `(x, y)` with exact pixel size `size` using the cached Lanczos-2 premultiplied DIB + `AlphaBlend`.
pub(crate) unsafe fn draw(
    dc: HDC,
    icon: HICON,
    x: i32,
    y: i32,
    size: i32,
    dark: f32,
    contrast: Option<(u32, u32)>,
) -> bool {
    if icon.is_null() || size <= 0 {
        return false;
    }
    let key = cache_key(icon, size, dark, contrast);
    let hit = CACHE.with_borrow(|m| m.get(&key).map(|d| d.blit(dc, x, y, size)));
    if let Some(ok) = hit {
        return ok;
    }
    let Some(dib) = build_dib(icon, size, dark, contrast) else {
        return false;
    };
    let ok = dib.blit(dc, x, y, size);
    CACHE.with_borrow_mut(|m| {
        if m.len() >= MAX_CACHE_ENTRIES {
            m.clear();
        }
        m.insert(key, dib);
    });
    ok
}

/// Uncached supersampled draw for ephemeral icon handles (e.g. tray icons that destroy and reuse HICON values).
pub(crate) unsafe fn draw_temp(dc: HDC, icon: HICON, x: i32, y: i32, size: i32) -> bool {
    if icon.is_null() || size <= 0 {
        return false;
    }
    let Some(dib) = build_dib(icon, size, 0.0, None) else {
        return false;
    };
    dib.blit(dc, x, y, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_premul(px: &[u8]) {
        for (i, p) in px.chunks_exact(4).enumerate() {
            assert!(
                p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
                "pixel {i} violates premul invariant: {p:?}"
            );
        }
    }

    #[test]
    fn premul_invariant_holds_after_lanczos_downsample() {
        for (sw, dw) in [(96u32, 24u32), (128u32, 32u32)] {
            let mut src = vec![0u8; (sw * sw * 4) as usize];
            for y in 0..sw {
                for x in 0..sw {
                    let i = ((y * sw + x) * 4) as usize;
                    let checker = ((x / 4) + (y / 4)) % 2 == 0;
                    if checker {
                        src[i] = 255;
                        src[i + 1] = 255;
                        src[i + 2] = 255;
                        src[i + 3] = 255;
                    } else {
                        src[i + 3] = 0;
                    }
                }
            }
            let out = downsample_bgra(&src, sw, sw, dw, dw);
            assert_eq!(out.len(), (dw * dw * 4) as usize);
            assert_premul(&out);
        }
    }

    #[test]
    fn transparent_background_stays_zero_halo() {
        let sw = 96u32;
        let dw = 24u32;
        let mut src = vec![0u8; (sw * sw * 4) as usize];
        let c = sw as f32 / 2.0;
        for y in 0..sw {
            for x in 0..sw {
                let dx = x as f32 + 0.5 - c;
                let dy = y as f32 + 0.5 - c;
                if dx * dx + dy * dy <= 24.0 * 24.0 {
                    let i = ((y * sw + x) * 4) as usize;
                    src[i] = 30;
                    src[i + 1] = 60;
                    src[i + 2] = 240;
                    src[i + 3] = 255;
                }
            }
        }
        let out = downsample_bgra(&src, sw, sw, dw, dw);
        assert_premul(&out);
        let mut has_aa = false;
        for p in out.chunks_exact(4) {
            if p[3] == 0 {
                assert_eq!([p[0], p[1], p[2]], [0, 0, 0]);
            } else if p[3] < 255 {
                has_aa = true;
            }
        }
        assert!(has_aa, "expected smooth anti-aliased edge pixels");
    }

    #[test]
    fn identity_size_is_bit_exact() {
        let src: Vec<u8> = (0..(32 * 32 * 4)).map(|i| (i * 37 % 251) as u8).collect();
        assert_eq!(downsample_bgra(&src, 32, 32, 32, 32), src);
    }

    #[test]
    fn legacy_mask_preserves_transparent_icons() {
        let mut empty = [0u8; 16];
        let mask_zero = [0u8; 16];
        apply_legacy_mask(&mut empty, &mask_zero);
        assert_eq!(empty, [0u8; 16]);

        let mut colored = [10u8, 20, 30, 0, 40, 50, 60, 0];
        let mask = [0u8, 0, 0, 0, 255, 255, 255, 0];
        apply_legacy_mask(&mut colored, &mask);
        assert_eq!(colored, [10, 20, 30, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn source_load_px_supersamples_within_icon_bounds() {
        assert_eq!(source_load_px(16), 64);
        assert_eq!(source_load_px(24), 72);
        assert_eq!(source_load_px(26), 78);
        assert_eq!(source_load_px(32), 96);
        assert_eq!(source_load_px(48), 144);
        assert_eq!(source_load_px(128), 256);
    }

    #[test]
    fn looks_premultiplied_distinguishes_straight_from_pargb() {
        let straight = [255u8, 128, 64, 128];
        let pargb = [128u8, 64, 32, 128];
        let opaque = [255u8, 200, 100, 255];
        assert!(!looks_premultiplied(&straight));
        assert!(looks_premultiplied(&pargb));
        assert!(!looks_premultiplied(&opaque));
    }

    #[test]
    fn bilinear_premul_preserves_invariants_and_zero_halo() {
        let sw = 64u32;
        let dw = 42u32;
        let mut src = vec![0u8; (sw * sw * 4) as usize];
        for y in 16..48 {
            for x in 16..48 {
                let i = ((y * sw + x) * 4) as usize;
                src[i] = 20;
                src[i + 1] = 180;
                src[i + 2] = 255;
                src[i + 3] = 255;
            }
        }
        let mut dst = vec![0u8; (dw * dw * 4) as usize];
        bilinear_premul_bgra(&src, sw, sw, dw, dw, &mut dst);
        assert_premul(&dst);
        for p in dst.chunks_exact(4) {
            if p[3] == 0 {
                assert_eq!([p[0], p[1], p[2]], [0, 0, 0]);
            }
        }
    }
}
