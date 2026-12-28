//! Low-overhead background `16:9` live scene preview worker (`4 Hz`, `0.0%` CPU when parked)
//! and UI-thread real application `HICON` cache.

use super::{cfg::CaptureMode, plan::Rt};
use std::{
    collections::HashMap,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Storage::Xps::PrintWindow,
    UI::{
        Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGetFileInfoW},
        WindowsAndMessaging::*,
    },
};

pub(crate) const PREVIEW_READY_MSG: u32 = WM_APP + 10;
pub(crate) const PREV_W: i32 = 384;
pub(crate) const PREV_H: i32 = 216;
const PW_RENDERFULLCONTENT: u32 = 2;
const GCLP_HICON: i32 = -14;
const GCLP_HICONSM: i32 = -34;

/// Fits `(src_w, src_h)` centered inside `stage` preserving aspect ratio.
pub(crate) fn aspect_fit_rect(stage: RECT, src_w: i32, src_h: i32) -> RECT {
    let sw = (stage.right - stage.left).max(1) as f64;
    let sh = (stage.bottom - stage.top).max(1) as f64;
    if src_w <= 0 || src_h <= 0 {
        return stage;
    }
    let scale = (sw / src_w as f64).min(sh / src_h as f64);
    let dw = ((src_w as f64 * scale).round() as i32).clamp(1, stage.right - stage.left);
    let dh = ((src_h as f64 * scale).round() as i32).clamp(1, stage.bottom - stage.top);
    let left = stage.left + ((stage.right - stage.left) - dw) / 2;
    let top = stage.top + ((stage.bottom - stage.top) - dh) / 2;
    RECT { left, top, right: left + dw, bottom: top + dh }
}

/// UI-thread cache mapping `(hwnd, exe_lower)` to a small `HICON`. Destroys only icons owned by `SHGetFileInfoW`.
pub(crate) struct IconCache {
    map: HashMap<isize, (HICON, bool)>,
}

impl IconCache {
    pub(crate) fn new() -> Self {
        Self { map: HashMap::new() }
    }

    pub(crate) unsafe fn get_for_window(&mut self, hwnd: isize, exe_path: &str) -> Option<HICON> {
        if let Some((h, _)) = self.map.get(&hwnd) {
            return (!h.is_null()).then_some(*h);
        }
        let hw = hwnd as HWND;
        let mut owned = false;
        let mut icon: HICON = null_mut();
        if !hw.is_null() && IsWindow(hw) != 0 {
            let mut out = 0usize;
            for kind in [2usize /* ICON_SMALL2 */, 0usize /* ICON_SMALL */, 1usize /* ICON_BIG */] {
                if SendMessageTimeoutW(hw, WM_GETICON, kind, 0, SMTO_ABORTIFHUNG, 60, &mut out) != 0 && out != 0 {
                    icon = out as HICON;
                    break;
                }
            }
            if icon.is_null() {
                let c1 = GetClassLongPtrW(hw, GCLP_HICONSM);
                let c2 = GetClassLongPtrW(hw, GCLP_HICON);
                let p = if c1 != 0 { c1 } else { c2 };
                if p != 0 {
                    icon = p as HICON;
                }
            }
        }
        if icon.is_null() && !exe_path.is_empty() {
            let mut sfi: SHFILEINFOW = zeroed();
            let wp = crate::wide(exe_path);
            if SHGetFileInfoW(wp.as_ptr(), 0, &mut sfi, size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_SMALLICON) != 0 && !sfi.hIcon.is_null() {
                icon = sfi.hIcon;
                owned = true;
            }
        }
        self.map.insert(hwnd, (icon, owned));
        (!icon.is_null()).then_some(icon)
    }

    pub(crate) fn clear(&mut self) {
        for (_, (h, owned)) in self.map.drain() {
            if owned && !h.is_null() {
                unsafe { DestroyIcon(h) };
            }
        }
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PreviewTarget {
    pub active: bool,
    pub mode: CaptureMode,
    pub hwnd: isize,
    pub mon_rect: Rt,
    pub notify_hwnd: isize,
}

impl Default for PreviewTarget {
    fn default() -> Self {
        Self { active: false, mode: CaptureMode::Monitor, hwnd: 0, mon_rect: (0, 0, 1920, 1080), notify_hwnd: 0 }
    }
}

#[derive(Clone)]
pub(crate) struct PreviewFrame {
    pub bgra: Vec<u8>,
    pub src_w: i32,
    pub src_h: i32,
    pub alt_tab_shield: bool,
}

struct Shared {
    target: PreviewTarget,
    latest: Option<PreviewFrame>,
    stop: bool,
    is_parked: bool,
}

/// Condvar-parked `4 Hz` background capture worker for Studio's live `16:9` preview stage.
pub(crate) struct PreviewWorker {
    shared: Arc<(Mutex<Shared>, Condvar)>,
}

impl PreviewWorker {
    pub(crate) fn new() -> Self {
        let shared = Arc::new((
            Mutex::new(Shared {
                target: PreviewTarget::default(),
                latest: None,
                stop: false,
                is_parked: true,
            }),
            Condvar::new(),
        ));
        let ws = shared.clone();
        thread::spawn(move || {
            let mut last_good: Option<PreviewFrame> = None;
            loop {
                let target = {
                    let (lock, cv) = &*ws;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while (!g.target.active || g.target.notify_hwnd == 0) && !g.stop {
                        g.is_parked = true;
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    if g.stop {
                        break;
                    }
                    g.is_parked = false;
                    g.target.clone()
                };

                let nh = target.notify_hwnd as HWND;
                if unsafe { IsWindow(nh) == 0 || IsIconic(nh) != 0 } {
                    thread::sleep(Duration::from_millis(250));
                    continue;
                }

                let frame = unsafe { capture_one(&target, last_good.as_ref()) };
                if let Some(f) = frame {
                    if !f.alt_tab_shield {
                        last_good = Some(f.clone());
                    }
                    let (lock, _) = &*ws;
                    if let Ok(mut g) = lock.lock() {
                        g.latest = Some(f);
                    }
                    unsafe { PostMessageW(nh, PREVIEW_READY_MSG, 0, 0) };
                }

                // Wait 250 ms or wake immediately if deactivated / stopped.
                let (lock, cv) = &*ws;
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !g.stop && g.target.active {
                    let _ = cv.wait_timeout(g, Duration::from_millis(250));
                }
            }
        });
        Self { shared }
    }

    pub(crate) fn update_target(&self, target: PreviewTarget) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            if g.target != target {
                let wake = target.active != g.target.active || target.hwnd != g.target.hwnd || target.mon_rect != g.target.mon_rect;
                g.target = target;
                if wake {
                    cv.notify_one();
                }
            }
        }
    }

    pub(crate) fn latest(&self) -> Option<PreviewFrame> {
        let (lock, _) = &*self.shared;
        lock.lock().ok().and_then(|g| g.latest.clone())
    }

    #[cfg(test)]
    pub(crate) fn is_parked(&self) -> bool {
        let (lock, _) = &*self.shared;
        lock.lock().ok().is_some_and(|g| g.is_parked)
    }

    #[cfg(test)]
    pub(crate) fn is_target_active(&self) -> bool {
        let (lock, _) = &*self.shared;
        lock.lock().ok().is_some_and(|g| g.target.active)
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.stop = true;
            g.target.active = false;
            cv.notify_all();
        }
    }
}

unsafe fn copy_dc_to_bgra(src_dc: HDC, sx: i32, sy: i32, sw: i32, sh: i32) -> Option<Vec<u8>> {
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let scr = GetDC(null_mut());
    let mem = CreateCompatibleDC(scr);
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: PREV_W,
        biHeight: -PREV_H,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..zeroed()
    };
    let mut bits = null_mut();
    let bmp = CreateDIBSection(scr, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    ReleaseDC(null_mut(), scr);
    if bmp.is_null() || bits.is_null() {
        DeleteDC(mem);
        return None;
    }
    let old = SelectObject(mem, bmp);
    SetStretchBltMode(mem, HALFTONE);
    SetBrushOrgEx(mem, 0, 0, null_mut());
    StretchBlt(mem, 0, 0, PREV_W, PREV_H, src_dc, sx, sy, sw, sh, SRCCOPY);
    GdiFlush();
    let out = std::slice::from_raw_parts(bits.cast::<u8>(), (PREV_W * PREV_H * 4) as usize).to_vec();
    SelectObject(mem, old);
    DeleteObject(bmp);
    DeleteDC(mem);
    Some(out)
}

unsafe fn capture_one(t: &PreviewTarget, last_good: Option<&PreviewFrame>) -> Option<PreviewFrame> {
    if t.mode == CaptureMode::Window && t.hwnd != 0 {
        let hw = t.hwnd as HWND;
        if IsWindow(hw) != 0 && IsIconic(hw) != 0 {
            let mut held = last_good.cloned().unwrap_or(PreviewFrame {
                bgra: vec![0u8; (PREV_W * PREV_H * 4) as usize],
                src_w: (t.mon_rect.2 - t.mon_rect.0).max(1920),
                src_h: (t.mon_rect.3 - t.mon_rect.1).max(1080),
                alt_tab_shield: true,
            });
            held.alt_tab_shield = true;
            return Some(held);
        }
        if IsWindow(hw) != 0 {
            let mut wr: RECT = zeroed();
            if GetWindowRect(hw, &mut wr) != 0 && wr.right - wr.left >= 160 && wr.bottom - wr.top >= 120 {
                let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
                let scr = GetDC(null_mut());
                let src_dc = CreateCompatibleDC(scr);
                let src_bmp = CreateCompatibleBitmap(scr, ww, wh);
                ReleaseDC(null_mut(), scr);
                if !src_bmp.is_null() {
                    let old = SelectObject(src_dc, src_bmp);
                    let printed = PrintWindow(hw, src_dc, PW_RENDERFULLCONTENT) != 0;
                    let frame = if printed {
                        copy_dc_to_bgra(src_dc, 0, 0, ww, wh).map(|bgra| PreviewFrame { bgra, src_w: ww, src_h: wh, alt_tab_shield: false })
                    } else {
                        None
                    };
                    SelectObject(src_dc, old);
                    DeleteObject(src_bmp);
                    DeleteDC(src_dc);
                    if frame.is_some() {
                        return frame;
                    }
                }
            }
        }
    }

    let (l, top, r, b) = t.mon_rect;
    let (mw, mh) = (r - l, b - top);
    if mw <= 0 || mh <= 0 {
        return None;
    }
    let scr = GetDC(null_mut());
    let bgra = copy_dc_to_bgra(scr, l, top, mw, mh);
    ReleaseDC(null_mut(), scr);
    bgra.map(|b| PreviewFrame { bgra: b, src_w: mw, src_h: mh, alt_tab_shield: false })
}

#[allow(dead_code)]
fn _unused_null_guard() {
    let _ = null::<u8>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fit_centers_ultrawide_and_4_by_3_inside_16_by_9_stage() {
        let stage = RECT { left: 0, top: 0, right: 384, bottom: 216 };
        let exact = aspect_fit_rect(stage, 1920, 1080);
        assert_eq!((exact.left, exact.top, exact.right, exact.bottom), (0, 0, 384, 216));

        let wide = aspect_fit_rect(stage, 3440, 1440);
        assert_eq!(wide.left, 0);
        assert_eq!(wide.right, 384);
        assert!(wide.top > 20 && wide.bottom < 196);
        assert!(wide.top.abs_diff(stage.bottom - wide.bottom) <= 1);

        let classic = aspect_fit_rect(stage, 1024, 768);
        assert_eq!(classic.top, 0);
        assert_eq!(classic.bottom, 216);
        assert!(classic.left > 40 && classic.right < 344);
        assert!(classic.left.abs_diff(stage.right - classic.right) <= 1);
    }

    #[test]
    fn preview_worker_stays_parked_when_inactive() {
        let w = PreviewWorker::new();
        std::thread::sleep(Duration::from_millis(25));
        assert!(w.is_parked());
        assert!(w.latest().is_none());
    }
}
