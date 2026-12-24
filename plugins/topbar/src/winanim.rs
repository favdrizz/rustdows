//! Window transition helper for `topbar`.
//!
//! Window minimize, restore, snap, and close transitions are delegated directly to Windows DWM
//! (`dwm.exe`) via the fixed x64 `HSHELL_GETMINRECT` (`SMALL_RECT`) shell hook, so every window
//! animates as a single GPU-composited surface straight to/from its Oxid dock icon with zero
//! duplicate overlay thumbnails, zero `BitBlt` VRAM readbacks, and zero CPU scaling.

use std::{
    mem::{size_of, zeroed},
    sync::atomic::{AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect},
    System::Threading::GetCurrentThreadId,
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        },
        WindowsAndMessaging::{GetWindowRect, SW_MINIMIZE, ShowWindowAsync},
    },
};

use crate::vsync;

static UI_TID: AtomicU32 = AtomicU32::new(0);

/// Records the main `topbar` UI thread ID.
pub(crate) fn init_ui_thread() {
    UI_TID.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
}

struct Pmv2(DPI_AWARENESS_CONTEXT);
impl Pmv2 {
    unsafe fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for Pmv2 {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

/// Minimizes `w` asynchronously so DWM animates it natively into the Oxid dock icon reported by `HSHELL_GETMINRECT`.
pub(crate) unsafe fn minimize(w: HWND, _icon_rect: RECT) {
    ShowWindowAsync(w, SW_MINIMIZE);
}

/// Ensures the retired `WinAnim` VSync slot stays idle.
pub(crate) unsafe fn tick() {
    vsync::cancel(vsync::Slot::WinAnim);
}

/// Ensures the retired `WinAnim` VSync slot stays idle.
pub(crate) unsafe fn cancel_all() {
    vsync::cancel(vsync::Slot::WinAnim);
}

/// Helper returning the bottom-center of `w`'s monitor when no exact taskbar button rect is available.
pub(crate) unsafe fn fallback_icon_rect(w: HWND) -> RECT {
    let _pm = Pmv2::enter();
    let mut r = RECT::default();
    let _ = GetWindowRect(w, &mut r);
    let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(mon, &mut mi) != 0 {
        let cx = (mi.rcMonitor.left + mi.rcMonitor.right) / 2;
        let cy = mi.rcMonitor.bottom - 24;
        return RECT { left: cx - 24, top: cy - 24, right: cx + 24, bottom: cy + 24 };
    }
    RECT { left: 936, top: 1032, right: 984, bottom: 1080 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_thread_id_is_recorded() {
        let prev = UI_TID.load(Ordering::Acquire);
        init_ui_thread();
        assert_eq!(UI_TID.load(Ordering::Acquire), unsafe { GetCurrentThreadId() });
        UI_TID.store(prev, Ordering::Release);
    }

    #[test]
    fn fallback_icon_rect_is_non_empty_square() {
        let r = unsafe { fallback_icon_rect(std::ptr::null_mut()) };
        assert_eq!(r.right - r.left, 48);
        assert_eq!(r.bottom - r.top, 48);
    }
}
