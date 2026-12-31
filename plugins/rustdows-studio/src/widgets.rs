//! Apple/Oxid Liquid Glass UI widgets for Rustdows Studio (pure GDI+ & spring-ready primitives).

use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::{
        Gdi::*,
        GdiPlus::{
            FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC,
            GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush,
            GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawLine, GdipDrawPath,
            GdipFillPath, GdipSetPixelOffsetMode, GdipSetSmoothingMode, GpBrush, GpGraphics,
            GpPath, GpPen, GpSolidFill, PixelOffsetModeHalf, SmoothingModeAntiAlias,
        },
    },
    UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, HICON},
};
use rustdows_common::style::rgb;

const UNIT_PIXEL: i32 = 2;

pub(crate) fn argb(colorref: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;
    (a << 24) | (r << 16) | (g << 8) | b
}

pub(crate) fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |ca: u32, cb: u32| ((ca as f32) + ((cb as f32) - (ca as f32)) * t).round().clamp(0.0, 255.0) as u8;
    rgb(
        lerp(a & 0xFF, b & 0xFF),
        lerp((a >> 8) & 0xFF, (b >> 8) & 0xFF),
        lerp((a >> 16) & 0xFF, (b >> 16) & 0xFF),
    )
}

unsafe fn add_round_rect(path: *mut GpPath, x: f32, y: f32, w: f32, h: f32, d: f32) {
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
}

pub(crate) unsafe fn fill_round_bordered(
    dc: HDC,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rad: f32,
    fill_col: u32,
    fill_alpha: f32,
    stroke_col: u32,
    stroke_alpha: f32,
    stroke_w: f32,
) {
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let mut g: *mut GpGraphics = null_mut();
    let d = (rad * 2.0).min(w).min(h);
    if d <= 0.5 || GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
        let br = CreateSolidBrush(fill_col);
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
        add_round_rect(path, x, y, w, h, d);
        if fill_alpha > 0.001 {
            let mut br: *mut GpSolidFill = null_mut();
            if GdipCreateSolidFill(argb(fill_col, fill_alpha), &mut br) == 0 && !br.is_null() {
                GdipFillPath(g, br as *mut GpBrush, path);
                GdipDeleteBrush(br as *mut GpBrush);
            }
        }
        if stroke_alpha > 0.001 && stroke_w > 0.01 {
            let mut pen: *mut GpPen = null_mut();
            if GdipCreatePen1(argb(stroke_col, stroke_alpha), stroke_w, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                GdipDrawPath(g, pen, path);
                GdipDeletePen(pen);
            }
        }
        GdipDeletePath(path);
    }
    GdipDeleteGraphics(g);
}

pub(crate) unsafe fn draw_glass_card(dc: HDC, rc: RECT, dpi: i32) {
    let rad = (13 * dpi / 96) as f32;
    let x = rc.left as f32;
    let y = rc.top as f32;
    let w = (rc.right - rc.left) as f32;
    let h = (rc.bottom - rc.top) as f32;
    fill_round_bordered(dc, x, y, w, h, rad, rgb(25, 26, 34), 0.97, rgb(84, 90, 110), 0.46, 1.0);
    // Subtle top specular glass glint + bottom inner depth rim
    let mut g: *mut GpGraphics = null_mut();
    if w > rad * 2.0 && GdipCreateFromHDC(dc, &mut g) == 0 && !g.is_null() {
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        let mut pen: *mut GpPen = null_mut();
        if GdipCreatePen1(argb(rgb(255, 255, 255), 0.13), 1.0, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
            GdipDrawLine(g, pen, x + rad, y + 1.0, x + w - rad, y + 1.0);
            GdipDeletePen(pen);
        }
        let mut bpen: *mut GpPen = null_mut();
        if GdipCreatePen1(argb(rgb(0, 0, 0), 0.28), 1.0, UNIT_PIXEL, &mut bpen) == 0 && !bpen.is_null() {
            GdipDrawLine(g, bpen, x + rad, y + h - 1.0, x + w - rad, y + h - 1.0);
            GdipDeletePen(bpen);
        }
        GdipDeleteGraphics(g);
    }
}

/// Recessed segmented control track with a spring-animated sliding active pill.
pub(crate) unsafe fn draw_segmented(
    dc: HDC,
    rc: RECT,
    items: &[&str],
    anim_idx: f32,
    hover_idx: Option<usize>,
    dpi: i32,
    font: HFONT,
    accent: u32,
) -> Vec<RECT> {
    let count = items.len();
    if count == 0 {
        return Vec::new();
    }
    let rad = (9 * dpi / 96) as f32;
    let pad = (3 * dpi / 96).max(2);
    fill_round_bordered(
        dc,
        rc.left as f32,
        rc.top as f32,
        (rc.right - rc.left) as f32,
        (rc.bottom - rc.top) as f32,
        rad,
        rgb(15, 16, 21),
        1.0,
        rgb(62, 66, 80),
        0.48,
        1.0,
    );

    let inner_w = (rc.right - rc.left - pad * 2).max(1) as f32;
    let seg_w = inner_w / count as f32;
    let inner_h = (rc.bottom - rc.top - pad * 2).max(1) as f32;
    let clamped = anim_idx.clamp(0.0, (count - 1) as f32);

    // Sliding highlight pill
    let px = rc.left as f32 + pad as f32 + seg_w * clamped;
    let py = (rc.top + pad) as f32;
    let p_rad = (7 * dpi / 96) as f32;
    fill_round_bordered(dc, px, py, seg_w, inner_h, p_rad, accent, 0.96, rgb(255, 255, 255), 0.16, 1.0);

    let mut rects = Vec::with_capacity(count);
    SelectObject(dc, font);
    for (i, label) in items.iter().enumerate() {
        let l = (rc.left as f32 + pad as f32 + seg_w * i as f32).round() as i32;
        let r = (rc.left as f32 + pad as f32 + seg_w * (i + 1) as f32).round() as i32;
        let seg_rc = RECT { left: l, top: rc.top + pad, right: r, bottom: rc.bottom - pad };
        let dist = (clamped - i as f32).abs();
        if hover_idx == Some(i) && dist > 0.45 {
            crate::fill_round(dc, l as f32, (rc.top + pad) as f32, (r - l) as f32, inner_h, p_rad, rgb(255, 255, 255), 0.06);
        }
        let active_amt = (1.0 - dist.min(1.0)).clamp(0.0, 1.0);
        SetTextColor(dc, mix_rgb(rgb(176, 180, 196), rgb(255, 255, 255), active_amt));
        let mut tr = seg_rc;
        DrawTextW(dc, crate::wide(label).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        rects.push(seg_rc);
    }
    rects
}

pub(crate) unsafe fn draw_action_pill(
    dc: HDC,
    rc: RECT,
    label: &str,
    bg: u32,
    border: u32,
    text_col: u32,
    rad: i32,
    f: HFONT,
    hovered: bool,
) {
    let fbg = if hovered { mix_rgb(bg, rgb(255, 255, 255), 0.13) } else { bg };
    let fbdr = if hovered { mix_rgb(border, rgb(255, 255, 255), 0.22) } else { border };
    let x = rc.left as f32;
    let y = rc.top as f32;
    let w = (rc.right - rc.left) as f32;
    let h = (rc.bottom - rc.top) as f32;
    fill_round_bordered(
        dc,
        x,
        y,
        w,
        h,
        rad as f32,
        fbg,
        1.0,
        fbdr,
        0.58,
        1.0,
    );
    let mut g: *mut GpGraphics = null_mut();
    if w > (rad * 2) as f32 && GdipCreateFromHDC(dc, &mut g) == 0 && !g.is_null() {
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        let mut pen: *mut GpPen = null_mut();
        if GdipCreatePen1(argb(rgb(255, 255, 255), if hovered { 0.18 } else { 0.10 }), 1.0, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
            GdipDrawLine(g, pen, x + rad as f32, y + 1.0, x + w - rad as f32, y + 1.0);
            GdipDeletePen(pen);
        }
        GdipDeleteGraphics(g);
    }
    SelectObject(dc, f);
    SetTextColor(dc, text_col);
    let mut tr = rc;
    DrawTextW(dc, crate::wide(label).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

/// Apple/Oxid vector battery & Eco indicator capsule for laptop headers (hidden on desktops without a battery).
pub(crate) unsafe fn draw_battery_pill(
    dc: HDC,
    rc: RECT,
    bat: rustdows_common::power::BatteryStatus,
    eco_on: bool,
    hovered: bool,
    dpi: i32,
    f_xs: HFONT,
) {
    let pct = bat.percent.unwrap_or(100).min(100);
    let on_bat = bat.on_battery();
    let (base_bg, base_bdr, txt_col) = if bat.is_critical() {
        (rgb(82, 26, 28), rgb(245, 78, 68), rgb(255, 198, 194))
    } else if on_bat && bat.is_low() {
        (rgb(64, 46, 22), rgb(255, 184, 64), rgb(255, 222, 148))
    } else if on_bat && eco_on {
        (rgb(26, 48, 38), rgb(76, 198, 128), rgb(168, 246, 198))
    } else {
        (rgb(34, 37, 48), rgb(86, 96, 122), rgb(228, 234, 248))
    };
    let bg = if hovered { mix_rgb(base_bg, rgb(255, 255, 255), 0.12) } else { base_bg };
    let bdr = if hovered { mix_rgb(base_bdr, rgb(255, 255, 255), 0.20) } else { base_bdr };
    let rad = (8 * dpi / 96) as f32;
    fill_round_bordered(
        dc,
        rc.left as f32,
        rc.top as f32,
        (rc.right - rc.left) as f32,
        (rc.bottom - rc.top) as f32,
        rad,
        bg,
        1.0,
        bdr,
        0.62,
        1.0,
    );

    let sc_px = |v: i32| (v * dpi / 96).max(1);
    let bw = sc_px(18);
    let bh = sc_px(10);
    let bx = rc.left + sc_px(8);
    let by = (rc.top + rc.bottom - bh) / 2;
    // Outer battery shell
    fill_round_bordered(
        dc,
        bx as f32,
        by as f32,
        bw as f32,
        bh as f32,
        (2.5 * dpi as f32 / 96.0).max(1.5),
        rgb(16, 18, 24),
        0.65,
        txt_col,
        0.75,
        1.1,
    );
    // Terminal nub
    let nub_w = (2 * dpi / 96).max(1);
    let nub_h = (4 * dpi / 96).max(2);
    crate::fill_round(
        dc,
        (bx + bw + 1) as f32,
        ((rc.top + rc.bottom - nub_h) / 2) as f32,
        nub_w as f32,
        nub_h as f32,
        1.0,
        txt_col,
        0.65,
    );
    // Inner charge fill
    let pad = (2 * dpi / 96).max(1);
    let max_fw = (bw - pad * 2).max(2) as f32;
    let fw = (max_fw * (pct.max(6) as f32 / 100.0)).clamp(1.5, max_fw);
    let fill_col = if bat.ac_online || bat.charging {
        rgb(48, 209, 88)
    } else if pct <= 15 {
        rgb(255, 69, 58)
    } else if pct <= 25 || bat.battery_saver {
        rgb(255, 196, 46)
    } else if eco_on {
        rgb(72, 218, 136)
    } else {
        rgb(232, 238, 252)
    };
    crate::fill_round(
        dc,
        (bx + pad) as f32,
        (by + pad) as f32,
        fw,
        (bh - pad * 2).max(2) as f32,
        1.2,
        fill_col,
        0.96,
    );

    let lbl = if bat.charging || bat.ac_online {
        format!("⚡{pct}%")
    } else if eco_on {
        format!("{pct}%·E")
    } else {
        format!("{pct}%")
    };
    SelectObject(dc, f_xs);
    SetTextColor(dc, txt_col);
    let mut tr = RECT {
        left: bx + bw + nub_w + sc_px(4),
        top: rc.top,
        right: rc.right - sc_px(5),
        bottom: rc.bottom,
    };
    DrawTextW(dc, crate::wide(&lbl).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
}

/// iOS / macOS Liquid Glass sliding toggle switch (`anim_0_1`: 0.0 off .. 1.0 on).
pub(crate) unsafe fn draw_switch(dc: HDC, rc: RECT, anim_0_1: f32, hovered: bool, accent: u32) {
    let t = anim_0_1.clamp(0.0, 1.0);
    let h = (rc.bottom - rc.top) as f32;
    let w = (rc.right - rc.left) as f32;
    let off_col = if hovered { rgb(66, 68, 82) } else { rgb(50, 52, 64) };
    let track_col = mix_rgb(off_col, accent, t);
    fill_round_bordered(dc, rc.left as f32, rc.top as f32, w, h, h * 0.5, track_col, 1.0, rgb(255, 255, 255), 0.14 + 0.08 * t, 1.0);

    let pad = (h * 0.14).max(2.0);
    let kd = h - pad * 2.0;
    let kx = rc.left as f32 + pad + (w - kd - pad * 2.0) * t;
    let ky = rc.top as f32 + pad;
    fill_round_bordered(dc, kx, ky, kd, kd, kd * 0.5, rgb(255, 255, 255), 1.0, rgb(0, 0, 0), 0.16, 0.75);
}

/// Glass dropdown selector with real app `HICON` (or fluent glyph fallback), title, optional badge pill, and chevron.
pub(crate) unsafe fn draw_icon_dropdown(
    dc: HDC,
    rc: RECT,
    icon: Option<HICON>,
    fallback_glyph: &str,
    title: &str,
    badge: Option<&str>,
    hovered: bool,
    dpi: i32,
    f_txt: HFONT,
    f_sm: HFONT,
    f_ico: HFONT,
) {
    let bg = if hovered { rgb(48, 50, 62) } else { rgb(36, 37, 46) };
    let stroke = if hovered { rgb(118, 124, 150) } else { rgb(74, 78, 96) };
    let rad = (8 * dpi / 96) as f32;
    fill_round_bordered(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, rad, bg, 1.0, stroke, 0.6, 1.0);

    let ico_sz = 16 * dpi / 96;
    let ix = rc.left + 9 * dpi / 96;
    let iy = (rc.top + rc.bottom - ico_sz) / 2;
    if let Some(hi) = icon && !hi.is_null() {
        DrawIconEx(dc, ix, iy, hi, ico_sz, ico_sz, 0, null_mut(), DI_NORMAL);
    } else {
        SelectObject(dc, f_ico);
        SetTextColor(dc, rgb(186, 194, 218));
        let mut ir = RECT { left: ix - 2, top: rc.top, right: ix + ico_sz + 2, bottom: rc.bottom };
        DrawTextW(dc, crate::wide(fallback_glyph).as_ptr(), -1, &mut ir, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    }

    let chev_w = 22 * dpi / 96;
    SelectObject(dc, f_ico);
    SetTextColor(dc, rgb(164, 168, 184));
    let mut cr = RECT { left: rc.right - chev_w, top: rc.top, right: rc.right - 4 * dpi / 96, bottom: rc.bottom };
    DrawTextW(dc, crate::wide("\u{E70D}").as_ptr(), -1, &mut cr, DT_SINGLELINE | DT_CENTER | DT_VCENTER);

    let mut text_right = rc.right - chev_w - 4 * dpi / 96;
    if let Some(btxt) = badge {
        let bw = (btxt.chars().count() as i32 * 6 + 14) * dpi / 96;
        let br = RECT {
            left: (text_right - bw).max(ix + ico_sz + 60 * dpi / 96),
            top: rc.top + 5 * dpi / 96,
            right: text_right,
            bottom: rc.bottom - 5 * dpi / 96,
        };
        if br.right > br.left + 20 {
            crate::fill_round(dc, br.left as f32, br.top as f32, (br.right - br.left) as f32, (br.bottom - br.top) as f32, (5 * dpi / 96) as f32, rgb(255, 159, 10), 0.22);
            SelectObject(dc, f_sm);
            SetTextColor(dc, rgb(255, 184, 72));
            let mut btr = br;
            DrawTextW(dc, crate::wide(btxt).as_ptr(), -1, &mut btr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
            text_right = br.left - 6 * dpi / 96;
        }
    }

    SelectObject(dc, f_txt);
    SetTextColor(dc, rgb(236, 238, 246));
    let mut tr = RECT { left: ix + ico_sz + 8 * dpi / 96, top: rc.top, right: text_right.max(ix + ico_sz + 16), bottom: rc.bottom };
    DrawTextW(dc, crate::wide(title).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

/// Maps linear audio peak `0..=1000` onto calibrated `-48 dB .. 0 dB` normalized bar height `0.0..=1.0`.
pub(crate) fn peak_to_db_norm(peak_0_1000: u32) -> f32 {
    if peak_0_1000 == 0 {
        return 0.0;
    }
    let lin = (peak_0_1000.min(1000) as f32) / 1000.0;
    let db = 20.0 * lin.log10();
    ((db + 48.0) / 48.0).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PeakHoldState {
    pub hold_norm: f32,
    pub hold_until_ms: u64,
    pub clip_until_ms: u64,
}

impl PeakHoldState {
    pub(crate) fn update(&mut self, peak_0_1000: u32, now_ms: u64) -> bool {
        let prev_hold = self.hold_norm;
        let prev_clip = now_ms < self.clip_until_ms;
        let cur = peak_to_db_norm(peak_0_1000);
        if peak_0_1000 >= 985 {
            self.clip_until_ms = now_ms.saturating_add(1200);
        }
        if cur >= self.hold_norm {
            self.hold_norm = cur;
            self.hold_until_ms = now_ms.saturating_add(800);
        } else if now_ms >= self.hold_until_ms {
            self.hold_norm = (self.hold_norm - 0.028).max(cur);
        }
        let now_clip = now_ms < self.clip_until_ms;
        (self.hold_norm - prev_hold).abs() > 0.004 || now_clip != prev_clip
    }

    pub(crate) fn is_clipping(&self, now_ms: u64) -> bool {
        now_ms < self.clip_until_ms
    }

    pub(crate) fn is_animating(&self, peak_0_1000: u32, now_ms: u64) -> bool {
        let cur = peak_to_db_norm(peak_0_1000);
        self.hold_norm > cur + 0.005 || now_ms < self.clip_until_ms
    }
}

/// Calibrated `-48..0 dB` multi-zone VU meter with peak-hold line and `CLIP` latch.
pub(crate) unsafe fn draw_pro_vu(
    dc: HDC,
    rc: RECT,
    peak_0_1000: u32,
    hold: &PeakHoldState,
    muted: bool,
    now_ms: u64,
    dpi: i32,
    f_xs: HFONT,
) {
    let x = rc.left as f32;
    let y = rc.top as f32;
    let total_w = (rc.right - rc.left).max(20) as f32;
    let h = (rc.bottom - rc.top).max(6) as f32;
    let clip_w = (32 * dpi / 96) as f32;
    let bar_w = (total_w - clip_w - (6 * dpi / 96) as f32).max(12.0);
    let r = h * 0.45;

    crate::fill_round(dc, x, y, bar_w, h, r, rgb(18, 19, 25), 1.0);
    let norm = if muted { 0.0 } else { peak_to_db_norm(peak_0_1000) };

    if norm > 0.01 {
        let g_end = bar_w * 0.68;
        let a_end = bar_w * 0.88;
        let fill_w = bar_w * norm;
        // Green zone (-48..-15 dB)
        let gw = fill_w.min(g_end);
        if gw > 1.0 {
            crate::fill_round(dc, x, y, gw, h, r, rgb(48, 209, 88), 0.95);
        }
        // Amber zone (-15..-6 dB)
        if fill_w > g_end {
            let aw = (fill_w.min(a_end) - g_end).max(1.0);
            crate::fill_round(dc, x + g_end, y, aw, h, 1.5, rgb(255, 214, 10), 0.95);
        }
        // Red zone (-6..0 dB)
        if fill_w > a_end {
            let rw = (fill_w - a_end).max(1.0);
            crate::fill_round(dc, x + a_end, y, rw, h, r, rgb(255, 69, 58), 0.98);
        }
    }

    // Subtle calibration tick marks at -36, -18, -6 dB
    let tick_br = CreateSolidBrush(rgb(96, 102, 120));
    for frac in [0.25f32, 0.625, 0.875] {
        let tx = (x + bar_w * frac).round() as i32;
        FillRect(dc, &RECT { left: tx, top: rc.top + 1, right: tx + 1, bottom: rc.bottom - 1 }, tick_br);
    }
    DeleteObject(tick_br);

    // Peak-hold marker
    if !muted && hold.hold_norm > 0.02 {
        let hx = (x + bar_w * hold.hold_norm.clamp(0.0, 1.0) - 1.5).clamp(x, x + bar_w - 2.5);
        crate::fill_round(dc, hx, y, 2.5, h, 1.0, rgb(255, 255, 255), 0.9);
    }

    // CLIP indicator pill
    let clipping = !muted && hold.is_clipping(now_ms);
    let cx = x + bar_w + (6 * dpi / 96) as f32;
    crate::fill_round(
        dc,
        cx,
        y - 2.0,
        clip_w,
        h + 4.0,
        (4 * dpi / 96) as f32,
        if clipping { rgb(235, 52, 46) } else { rgb(36, 38, 46) },
        1.0,
    );
    SelectObject(dc, f_xs);
    SetTextColor(dc, if clipping { rgb(255, 255, 255) } else { rgb(110, 114, 128) });
    let mut cr = RECT { left: cx as i32, top: (y - 2.0) as i32, right: (cx + clip_w) as i32, bottom: (y + h + 2.0) as i32 };
    DrawTextW(dc, crate::wide("CLIP").as_ptr(), -1, &mut cr, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
}

/// Tactile Liquid Glass volume fader with optional 100% unity notch and hover knob expansion.
pub(crate) unsafe fn draw_fader(
    dc: HDC,
    rc: RECT,
    frac: f32,
    unity_frac: Option<f32>,
    hovered: bool,
    muted: bool,
    accent: u32,
    dpi: i32,
) {
    let f = frac.clamp(0.0, 1.0);
    let cy = (rc.top + rc.bottom) as f32 * 0.5;
    let th = (6 * dpi / 96).max(4) as f32;
    let w = (rc.right - rc.left).max(10) as f32;

    crate::fill_round(dc, rc.left as f32, cy - th * 0.5, w, th, th * 0.5, rgb(48, 50, 62), 1.0);
    if let Some(uf) = unity_frac {
        let ux = (rc.left as f32 + w * uf.clamp(0.0, 1.0)).round() as i32;
        let br = CreateSolidBrush(rgb(138, 144, 166));
        FillRect(dc, &RECT { left: ux, top: (cy - th * 1.45) as i32, right: ux + 1, bottom: (cy + th * 1.45) as i32 }, br);
        DeleteObject(br);
    }

    let col = if muted { rgb(104, 108, 120) } else { accent };
    let fw = (w * f).max(th);
    crate::fill_round(dc, rc.left as f32, cy - th * 0.5, fw, th, th * 0.5, col, 1.0);

    let kd = if hovered { (16 * dpi / 96) as f32 } else { (13 * dpi / 96) as f32 };
    let kx = (rc.left as f32 + w * f - kd * 0.5).clamp(rc.left as f32, rc.right as f32 - kd);
    fill_round_bordered(dc, kx, cy - kd * 0.5, kd, kd, kd * 0.5, rgb(252, 252, 255), 1.0, rgb(0, 0, 0), 0.25, 0.85);
}

/// Blits top-down BGRA pixel buffer into `dst` with `HALFTONE` filtering.
pub(crate) unsafe fn blit_bgra_rect(dc: HDC, dst: RECT, bgra: &[u8], src_w: i32, src_h: i32) {
    if src_w <= 0 || src_h <= 0 || bgra.len() < (src_w as usize * src_h as usize * 4) {
        return;
    }
    let dw = (dst.right - dst.left).max(1);
    let dh = (dst.bottom - dst.top).max(1);
    let mut bi: BITMAPINFO = std::mem::zeroed();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: src_w,
        biHeight: -src_h, // top-down
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    SetStretchBltMode(dc, HALFTONE);
    SetBrushOrgEx(dc, 0, 0, null_mut());
    StretchDIBits(
        dc,
        dst.left,
        dst.top,
        dw,
        dh,
        0,
        0,
        src_w,
        src_h,
        bgra.as_ptr().cast(),
        &bi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

pub(crate) unsafe fn draw_keycap(dc: HDC, x: i32, y: i32, h: i32, label: &str, dpi: i32, f: HFONT) -> i32 {
    SelectObject(dc, f);
    let mut measure = RECT { left: 0, top: 0, right: 0, bottom: h };
    DrawTextW(dc, crate::wide(label).as_ptr(), -1, &mut measure, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    let w = measure.right + 16 * dpi / 96;
    fill_round_bordered(
        dc,
        x as f32,
        y as f32,
        w as f32,
        h as f32,
        (6 * dpi / 96) as f32,
        rgb(40, 42, 52),
        1.0,
        rgb(112, 118, 138),
        0.55,
        1.0,
    );
    SetTextColor(dc, rgb(232, 236, 246));
    let mut tr = RECT { left: x, top: y, right: x + w, bottom: y + h };
    DrawTextW(dc, crate::wide(label).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
    w
}

pub(crate) unsafe fn draw_toast(dc: HDC, rc: RECT, text: &str, ok: bool, dpi: i32, f: HFONT) {
    let col = if ok { rgb(36, 136, 70) } else { rgb(186, 52, 48) };
    let bdr = if ok { rgb(90, 224, 130) } else { rgb(255, 118, 112) };
    fill_round_bordered(
        dc,
        rc.left as f32,
        rc.top as f32,
        (rc.right - rc.left) as f32,
        (rc.bottom - rc.top) as f32,
        (10 * dpi / 96) as f32,
        col,
        0.95,
        bdr,
        0.65,
        1.0,
    );
    SelectObject(dc, f);
    SetTextColor(dc, rgb(255, 255, 255));
    let mut tr = RECT { left: rc.left + 12 * dpi / 96, top: rc.top, right: rc.right - 12 * dpi / 96, bottom: rc.bottom };
    DrawTextW(dc, crate::wide(text).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

#[allow(dead_code)]
pub(crate) unsafe fn draw_rect_stroke(dc: HDC, rc: RECT, rad: f32, stroke_col: u32, alpha: f32, width: f32) {
    fill_round_bordered(dc, rc.left as f32, rc.top as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32, rad, 0, 0.0, stroke_col, alpha, width);
}

#[allow(dead_code)]
pub(crate) fn _unused_null_guard() {
    let _ = null::<u8>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_to_db_norm_maps_silence_mid_and_clip_monotonically() {
        let p0 = peak_to_db_norm(0);
        let p1 = peak_to_db_norm(10);
        let p2 = peak_to_db_norm(100);
        let p3 = peak_to_db_norm(500);
        let p4 = peak_to_db_norm(1000);
        assert_eq!(p0, 0.0);
        assert!(p1 > p0 && p1 < p2);
        assert!(p2 > 0.5 && p2 < 0.65);
        assert!(p3 > 0.85 && p3 < 0.90);
        assert_eq!(p4, 1.0);
    }

    #[test]
    fn peak_hold_retains_peak_and_decays_after_window() {
        let mut h = PeakHoldState::default();
        h.update(990, 100);
        let peak_val = h.hold_norm;
        assert!(peak_val > 0.98);
        assert!(h.is_clipping(150));

        // During 800 ms hold window, hold marker stays locked even if input drops to silence.
        h.update(0, 500);
        assert_eq!(h.hold_norm, peak_val);
        assert!(h.is_clipping(500));

        // After hold window expires, marker decays smoothly.
        h.update(0, 1000);
        assert!(h.hold_norm < peak_val);
        assert!(!h.is_clipping(1400));
    }

    #[test]
    fn mix_rgb_interpolates_channels_cleanly() {
        let a = rgb(0, 0, 0);
        let b = rgb(200, 100, 50);
        assert_eq!(mix_rgb(a, b, 0.0), a);
        assert_eq!(mix_rgb(a, b, 1.0), b);
        assert_eq!(mix_rgb(a, b, 0.5), rgb(100, 50, 25));
    }
}
