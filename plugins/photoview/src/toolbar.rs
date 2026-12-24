//! Floating Apple Preview-style glass toolbar, crop grid overlay, markup sub-pill, and toast for `photoview`.
use crate::editor::{self, CropRect, EditorMode, EditorState, MarkupTool};
use std::{mem::zeroed, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{RECT, SIZE},
    Graphics::{
        Gdi::*,
        GdiPlus::{
            FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
            GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath,
            GdipDeletePen, GdipDrawEllipse, GdipDrawLine, GdipDrawPath, GdipFillEllipse, GdipFillPath,
            GdipSetPixelOffsetMode, GdipSetSmoothingMode, GpBrush, GpGraphics, GpPath, GpPen, GpSolidFill,
            PixelOffsetModeHalf, SmoothingModeAntiAlias, UnitPixel,
        },
    },
};
use rustdows_common::{style::rgb, t};

const GLASS_BG: u32 = rgb(28, 28, 30);
const GLASS_RIM: u32 = 0x2EFF_FFFF;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarAction {
    Crop,
    Markup,
    Rotate,
    Copy,
    Save,
    Wallpaper,
    CropApply,
    CropCancel,
    Tool(MarkupTool),
    Undo,
    MarkupApply,
    Color(u8),
    Width(u8),
}

#[derive(Clone, Default)]
pub struct BarLayout {
    pub main_bar: RECT,
    pub main_items: Vec<(BarAction, RECT, &'static str, &'static str)>,
    pub sub_bar: Option<RECT>,
    pub sub_items: Vec<(BarAction, RECT)>,
    pub sub_sep: i32,
}

fn px(v: i32, scale: f32) -> i32 {
    (v as f32 * scale.max(1.0)).round() as i32
}

fn contains(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn argb(c: u32, a: u8) -> u32 {
    ((a as u32) << 24) | ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

pub fn build_layout(cw: i32, ch: i32, mode: EditorMode, scale: f32, y_offset: i32) -> BarLayout {
    let pad = px(6, scale);
    let gap = px(4, scale);
    let btn_h = px(34, scale);
    let specs: Vec<(BarAction, i32, &'static str, &'static str)> = match mode {
        EditorMode::Crop => vec![
            (BarAction::CropApply, px(98, scale), "\u{E73E}", t!("Применить", "Apply", tr: "Uygula", tw: "套用")),
            (BarAction::CropCancel, px(84, scale), "\u{E711}", t!("Отмена", "Cancel", tr: "İptal", tw: "取消")),
        ],
        EditorMode::Markup => vec![
            (BarAction::Tool(MarkupTool::Pen), px(34, scale), "\u{E76D}", ""),
            (BarAction::Tool(MarkupTool::Highlighter), px(34, scale), "\u{E7E6}", ""),
            (BarAction::Tool(MarkupTool::Rect), px(34, scale), "\u{E739}", ""),
            (BarAction::Tool(MarkupTool::Arrow), px(34, scale), "\u{E72A}", ""),
            (BarAction::Tool(MarkupTool::Blur), px(34, scale), "\u{E80A}", ""),
            (BarAction::Undo, px(34, scale), "\u{E7A7}", ""),
            (BarAction::MarkupApply, px(84, scale), "\u{E73E}", t!("Готово", "Done", tr: "Tamam", tw: "完成")),
        ],
        EditorMode::View => vec![
            (BarAction::Crop, px(76, scale), "\u{E7A8}", t!("Обрезка", "Crop", tr: "Kırp", tw: "裁切")),
            (BarAction::Markup, px(88, scale), "\u{E76D}", t!("Правка", "Markup", tr: "İşaretle", tw: "標記")),
            (BarAction::Rotate, px(36, scale), "\u{E7AD}", ""),
            (BarAction::Copy, px(82, scale), "\u{E8C8}", t!("Копир.", "Copy", tr: "Kopyala", tw: "複製")),
            (BarAction::Save, px(82, scale), "\u{E74E}", t!("Сохр.", "Save", tr: "Kaydet", tw: "儲存")),
            (BarAction::Wallpaper, px(112, scale), "\u{E91B}", t!("Обои", "Wallpaper", tr: "Duvar Kağıdı", tw: "桌布")),
        ],
    };
    let total_w = pad * 2 + specs.iter().map(|s| s.1).sum::<i32>() + gap * specs.len().saturating_sub(1) as i32;
    let total_h = pad * 2 + btn_h;
    let left = ((cw - total_w) / 2).max(px(12, scale));
    let top = (ch - total_h - px(18, scale) + y_offset).max(px(12, scale));
    let main_bar = RECT { left, top, right: left + total_w, bottom: top + total_h };
    let mut x = left + pad;
    let mut main_items = Vec::with_capacity(specs.len());
    for (act, w, glyph, label) in specs {
        main_items.push((act, RECT { left: x, top: top + pad, right: x + w, bottom: top + pad + btn_h }, glyph, label));
        x += w + gap;
    }

    let (sub_bar, sub_items, sub_sep) = if mode == EditorMode::Markup {
        let sp = px(8, scale);
        let sw = px(24, scale);
        let sgap = px(5, scale);
        let ssep = px(13, scale);
        let sh = px(36, scale);
        let sw_tot = sp * 2 + 7 * sw + 6 * sgap + ssep + 3 * sw + 2 * sgap;
        let sl = ((cw - sw_tot) / 2).max(px(12, scale));
        let st = (top - sh - px(8, scale)).max(px(12, scale));
        let mut sx = sl + sp;
        let sy = st + (sh - sw) / 2;
        let mut items = Vec::with_capacity(10);
        for i in 0..7u8 {
            items.push((BarAction::Color(i), RECT { left: sx, top: sy, right: sx + sw, bottom: sy + sw }));
            sx += sw + if i < 6 { sgap } else { 0 };
        }
        let sep_x = sx + ssep / 2;
        sx += ssep;
        for i in 0..3u8 {
            items.push((BarAction::Width(i), RECT { left: sx, top: sy, right: sx + sw, bottom: sy + sw }));
            sx += sw + if i < 2 { sgap } else { 0 };
        }
        (Some(RECT { left: sl, top: st, right: sl + sw_tot, bottom: st + sh }), items, sep_x)
    } else {
        (None, Vec::new(), 0)
    };

    BarLayout { main_bar, main_items, sub_bar, sub_items, sub_sep }
}

pub fn hit_test(layout: &BarLayout, x: i32, y: i32) -> Option<BarAction> {
    if let Some((_, r)) = layout.sub_items.iter().find(|(_, r)| contains(*r, x, y)) {
        return Some(*_act_of(*r, &layout.sub_items));
    }
    layout.main_items.iter().find(|(_, r, _, _)| contains(*r, x, y)).map(|(a, _, _, _)| *a)
}

fn _act_of(target: RECT, items: &[(BarAction, RECT)]) -> &BarAction {
    &items.iter().find(|(_, r)| r.left == target.left && r.top == target.top).unwrap().0
}

pub fn hits_chrome(layout: &BarLayout, x: i32, y: i32) -> bool {
    contains(layout.main_bar, x, y) || layout.sub_bar.is_some_and(|r| contains(r, x, y))
}

unsafe fn fill_rrect(dc: HDC, r: RECT, fill: u32, alpha: u8, rim: Option<u32>, rad: f32) {
    unsafe {
        let mut g: *mut GpGraphics = null_mut();
        if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
            return;
        }
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let d = rad.min(w).min(h).max(1.0);
        let mut path: *mut GpPath = null_mut();
        GdipCreatePath(FillModeAlternate, &mut path);
        GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
        let mut br: *mut GpSolidFill = null_mut();
        GdipCreateSolidFill(argb(fill, alpha), &mut br);
        if !br.is_null() {
            GdipFillPath(g, br as *mut GpBrush, path);
            GdipDeleteBrush(br as *mut GpBrush);
        }
        if let Some(rc) = rim {
            let mut pen: *mut GpPen = null_mut();
            if GdipCreatePen1(rc, 1.0, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                GdipDrawPath(g, pen, path);
                GdipDeletePen(pen);
            }
        }
        GdipDeletePath(path);
        GdipDeleteGraphics(g);
    }
}

/// Renders the dimmed outer mask, crisp Apple white border, 3×3 grid, circular handles, and `W × H` chip.
///
/// # Safety
/// `dc` must be a valid offscreen GDI context covering `cw x ch`.
pub unsafe fn paint_crop_overlay(dc: HDC, cw: i32, ch: i32, screen_rect: [f64; 4], crop: CropRect, scale: f32) {
    unsafe {
        let (l, t, r, b) = (
            screen_rect[0].round().clamp(0.0, cw as f64) as i32,
            screen_rect[1].round().clamp(0.0, ch as f64) as i32,
            screen_rect[2].round().clamp(0.0, cw as f64) as i32,
            screen_rect[3].round().clamp(0.0, ch as f64) as i32,
        );
        let one_dc = CreateCompatibleDC(dc);
        let one_bmp = CreateCompatibleBitmap(dc, 1, 1);
        if !one_dc.is_null() && !one_bmp.is_null() {
            let old = SelectObject(one_dc, one_bmp);
            PatBlt(one_dc, 0, 0, 1, 1, BLACKNESS);
            let bf = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 130, AlphaFormat: 0 };
            for (x, y, w, h) in [(0, 0, cw, t), (0, b, cw, ch - b), (0, t, l, b - t), (r, t, cw - r, b - t)] {
                if w > 0 && h > 0 {
                    AlphaBlend(dc, x, y, w, h, one_dc, 0, 0, 1, 1, bf);
                }
            }
            SelectObject(one_dc, old);
        }
        if !one_bmp.is_null() { DeleteObject(one_bmp); }
        if !one_dc.is_null() { DeleteDC(one_dc); }

        let mut g: *mut GpGraphics = null_mut();
        if GdipCreateFromHDC(dc, &mut g) == 0 && !g.is_null() {
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            let (fl, ft, fr, fb) = (l as f32, t as f32, r as f32, b as f32);
            let mut grid_pen: *mut GpPen = null_mut();
            if GdipCreatePen1(0x55FF_FFFF, 1.0, UnitPixel, &mut grid_pen) == 0 && !grid_pen.is_null() {
                for k in [1.0 / 3.0, 2.0 / 3.0] {
                    let gx = fl + (fr - fl) * k;
                    let gy = ft + (fb - ft) * k;
                    GdipDrawLine(g, grid_pen, gx, ft, gx, fb);
                    GdipDrawLine(g, grid_pen, fl, gy, fr, gy);
                }
                GdipDeletePen(grid_pen);
            }
            let mut pen: *mut GpPen = null_mut();
            if GdipCreatePen1(0xF5FF_FFFF, (1.5 * scale).max(1.5), UnitPixel, &mut pen) == 0 && !pen.is_null() {
                GdipDrawLine(g, pen, fl, ft, fr, ft);
                GdipDrawLine(g, pen, fr, ft, fr, fb);
                GdipDrawLine(g, pen, fr, fb, fl, fb);
                GdipDrawLine(g, pen, fl, fb, fl, ft);
                GdipDeletePen(pen);
            }
            let od = 11.0 * scale;
            let id = (od - 3.0 * scale).max(5.0);
            let (mut br_d, mut br_w): (*mut GpSolidFill, *mut GpSolidFill) = (null_mut(), null_mut());
            GdipCreateSolidFill(0xAA1C_1C1E, &mut br_d);
            GdipCreateSolidFill(0xFFFF_FFFF, &mut br_w);
            if !br_d.is_null() && !br_w.is_null() {
                for (hx, hy) in [(fl, ft), (fr, ft), (fl, fb), (fr, fb)] {
                    GdipFillEllipse(g, br_d as *mut GpBrush, hx - od * 0.5, hy - od * 0.5, od, od);
                    GdipFillEllipse(g, br_w as *mut GpBrush, hx - id * 0.5, hy - id * 0.5, id, id);
                }
            }
            if !br_d.is_null() { GdipDeleteBrush(br_d as *mut GpBrush); }
            if !br_w.is_null() { GdipDeleteBrush(br_w as *mut GpBrush); }
            GdipDeleteGraphics(g);
        }

        let chip_w = px(92, scale);
        let chip_h = px(24, scale);
        let cy = if t - chip_h - 8 >= 8 { t - chip_h - 8 } else { t + 8 };
        let chip = RECT { left: l.clamp(8, (cw - chip_w - 8).max(8)), top: cy, right: l.clamp(8, (cw - chip_w - 8).max(8)) + chip_w, bottom: cy + chip_h };
        fill_rrect(dc, chip, GLASS_BG, 232, Some(GLASS_RIM), 10.0 * scale);
        let font = CreateFontW(-px(12, scale), 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::ui_face()).as_ptr());
        let old = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(245, 245, 247));
        let txt = wide(&format!("{} \u{00D7} {}", crop.w(), crop.h()));
        let mut tr = chip;
        DrawTextW(dc, txt.as_ptr(), -1, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
        DeleteObject(font);
    }
}

/// Paints the floating Apple Preview toolbar (and optional Markup color/width pill).
///
/// # Safety
/// `dc` must be a valid offscreen GDI context.
pub unsafe fn paint_toolbar(dc: HDC, layout: &BarLayout, ed: &EditorState, hover: Option<BarAction>, alpha: f32, scale: f32) {
    if alpha <= 0.02 {
        return;
    }
    let a = (alpha.clamp(0.0, 1.0) * 238.0).round() as u8;
    let accent = rustdows_common::style::pal().accent;
    unsafe {
        fill_rrect(dc, layout.main_bar, GLASS_BG, a, Some(GLASS_RIM), 20.0 * scale);
        let f_ui = CreateFontW(-px(12, scale), 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::ui_face()).as_ptr());
        let f_ico = CreateFontW(-px(14, scale), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::icon_face()).as_ptr());
        SetBkMode(dc, TRANSPARENT as i32);
        for &(act, r, glyph, label) in &layout.main_items {
            let is_primary = matches!(act, BarAction::Wallpaper | BarAction::CropApply | BarAction::MarkupApply);
            let is_active = matches!(act, BarAction::Tool(t) if ed.tool == t);
            let is_hover = hover == Some(act);
            if is_primary {
                fill_rrect(dc, r, accent, (alpha * 255.0).round() as u8, None, 12.0 * scale);
            } else if is_active {
                fill_rrect(dc, r, rgb(64, 64, 68), (alpha * 245.0).round() as u8, Some(GLASS_RIM), 12.0 * scale);
            } else if is_hover {
                fill_rrect(dc, r, rgb(50, 50, 54), (alpha * 245.0).round() as u8, None, 12.0 * scale);
            }
            SetTextColor(dc, if is_primary { rustdows_common::style::on_accent() } else if is_active || is_hover { rgb(250, 250, 252) } else { rgb(210, 210, 216) });
            if label.is_empty() {
                let old = SelectObject(dc, f_ico);
                let wg = wide(glyph);
                let mut tr = r;
                DrawTextW(dc, wg.as_ptr(), -1, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old);
            } else {
                let wg = wide(glyph);
                let wl = wide(label);
                let (mut gs, mut ls): (SIZE, SIZE) = (zeroed(), zeroed());
                let old = SelectObject(dc, f_ico);
                GetTextExtentPoint32W(dc, wg.as_ptr(), wg.len().saturating_sub(1) as i32, &mut gs);
                SelectObject(dc, f_ui);
                GetTextExtentPoint32W(dc, wl.as_ptr(), wl.len().saturating_sub(1) as i32, &mut ls);
                let gap = px(5, scale);
                let sx = r.left + (((r.right - r.left) - (gs.cx + gap + ls.cx)) / 2).max(px(6, scale));
                SelectObject(dc, f_ico);
                let mut ir = RECT { left: sx, top: r.top, right: sx + gs.cx, bottom: r.bottom };
                DrawTextW(dc, wg.as_ptr(), -1, &mut ir, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, f_ui);
                let mut lr = RECT { left: ir.right + gap, top: r.top, right: r.right - px(6, scale), bottom: r.bottom };
                DrawTextW(dc, wl.as_ptr(), -1, &mut lr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old);
            }
        }
        DeleteObject(f_ui);
        DeleteObject(f_ico);

        if let Some(sb) = layout.sub_bar {
            fill_rrect(dc, sb, GLASS_BG, a, Some(GLASS_RIM), 18.0 * scale);
            let div = CreateSolidBrush(rgb(64, 64, 68));
            FillRect(dc, &RECT { left: layout.sub_sep, top: sb.top + px(8, scale), right: layout.sub_sep + 1, bottom: sb.bottom - px(8, scale) }, div);
            DeleteObject(div);
            let mut g: *mut GpGraphics = null_mut();
            if GdipCreateFromHDC(dc, &mut g) == 0 && !g.is_null() {
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                for &(act, r) in &layout.sub_items {
                    let (cx, cy) = ((r.left + r.right) as f32 * 0.5, (r.top + r.bottom) as f32 * 0.5);
                    match act {
                        BarAction::Color(i) => {
                            let d = 15.0 * scale;
                            let mut br: *mut GpSolidFill = null_mut();
                            GdipCreateSolidFill(argb(editor::COLORS[i as usize], 255), &mut br);
                            if !br.is_null() {
                                GdipFillEllipse(g, br as *mut GpBrush, cx - d * 0.5, cy - d * 0.5, d, d);
                                GdipDeleteBrush(br as *mut GpBrush);
                            }
                            if ed.color_idx == i {
                                let rd = d + 5.0 * scale;
                                let mut pen: *mut GpPen = null_mut();
                                if GdipCreatePen1(0xEEFF_FFFF, (1.5 * scale).max(1.5), UnitPixel, &mut pen) == 0 && !pen.is_null() {
                                    GdipDrawEllipse(g, pen, cx - rd * 0.5, cy - rd * 0.5, rd, rd);
                                    GdipDeletePen(pen);
                                }
                            }
                        }
                        BarAction::Width(i) => {
                            let d = (4.0 + i as f32 * 3.5) * scale;
                            let col = if ed.width_idx == i { 0xFFFF_FFFF } else { 0x99AE_AEB2 };
                            let mut br: *mut GpSolidFill = null_mut();
                            GdipCreateSolidFill(col, &mut br);
                            if !br.is_null() {
                                GdipFillEllipse(g, br as *mut GpBrush, cx - d * 0.5, cy - d * 0.5, d, d);
                                GdipDeleteBrush(br as *mut GpBrush);
                            }
                        }
                        _ => {}
                    }
                }
                GdipDeleteGraphics(g);
            }
        }
    }
}

/// Paints a short Apple status pill near the top center of the viewer.
///
/// # Safety
/// `dc` must be a valid offscreen GDI context.
pub unsafe fn paint_toast(dc: HDC, cw: i32, msg: &str, scale: f32) {
    if msg.is_empty() {
        return;
    }
    unsafe {
        let font = CreateFontW(-px(13, scale), 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::ui_face()).as_ptr());
        let old = SelectObject(dc, font);
        let wt = wide(msg);
        let mut sz: SIZE = zeroed();
        GetTextExtentPoint32W(dc, wt.as_ptr(), wt.len().saturating_sub(1) as i32, &mut sz);
        let w = sz.cx + px(30, scale);
        let h = px(32, scale);
        let r = RECT { left: (cw - w) / 2, top: px(16, scale), right: (cw + w) / 2, bottom: px(16, scale) + h };
        fill_rrect(dc, r, GLASS_BG, 238, Some(GLASS_RIM), 16.0 * scale);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(245, 245, 247));
        let mut tr = r;
        DrawTextW(dc, wt.as_ptr(), -1, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
        DeleteObject(font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_layouts_fit_viewport_and_hit_test_every_action() {
        for mode in [EditorMode::View, EditorMode::Crop, EditorMode::Markup] {
            let l = build_layout(1280, 800, mode, 1.0, 0);
            assert!(l.main_bar.left >= 0 && l.main_bar.right <= 1280 && l.main_bar.bottom <= 800);
            for &(act, r, _, _) in &l.main_items {
                assert_eq!(hit_test(&l, (r.left + r.right) / 2, (r.top + r.bottom) / 2), Some(act));
            }
            if mode == EditorMode::Markup {
                let sb = l.sub_bar.unwrap();
                assert!(sb.bottom < l.main_bar.top);
                for &(act, r) in &l.sub_items {
                    assert_eq!(hit_test(&l, (r.left + r.right) / 2, (r.top + r.bottom) / 2), Some(act));
                }
            }
        }
    }
}
