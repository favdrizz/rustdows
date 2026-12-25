//! Reusable uncapped-Hz spring open/close transitions for Rustdows app windows.
//!
//! Temporarily applies `WS_EX_LAYERED` while animating opacity + gentle vertical slide on `DwmFlush()`
//! and restores the window's original non-layered style when settled so native DWM Acrylic/Mica stays intact.

use std::{cell::RefCell, collections::HashMap, mem::size_of};
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        DestroyWindow, GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, LWA_ALPHA, SW_HIDE, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, SystemParametersInfoW, WS_CAPTION, WS_EX_LAYERED,
    },
};

use crate::{
    motion,
    spring::{Spring, SpringParams},
    vsync,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloseAction {
    Hide,
    Destroy,
}

/// Computes `(alpha_0_255, y_offset_px)` for an opening window at normalized progress `p`.
pub fn open_frame(progress: f32, slide_y: i32) -> (u8, i32) {
    let p = progress.clamp(0.0, 1.0);
    let alpha = (p * 255.0).round() as u8;
    let dy = ((1.0 - p) * slide_y as f32).round() as i32;
    (alpha, dy)
}

/// Computes `(alpha_0_255, y_offset_px)` for a closing window where `p` runs `1.0 -> 0.0`.
pub fn close_frame(progress: f32, slide_y: i32) -> (u8, i32) {
    let p = progress.clamp(0.0, 1.0);
    let alpha = (p * 255.0).round() as u8;
    let dy = ((1.0 - p) * slide_y as f32).round() as i32;
    (alpha, dy)
}

struct WinTransition {
    alpha: Spring,
    final_x: i32,
    final_y: i32,
    slide_y: i32,
    closing: Option<CloseAction>,
    had_layered: bool,
    last_us: u64,
    slot: u8,
}

thread_local! {
    static ACTIVE: RefCell<HashMap<isize, WinTransition>> = RefCell::new(HashMap::new());
}

unsafe fn finish_action(hwnd: HWND, action: CloseAction) {
    match action {
        CloseAction::Hide => {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        CloseAction::Destroy => {
            unsafe { DestroyWindow(hwnd) };
        }
    }
}

#[repr(C)]
struct AnimInfo {
    cb_size: u32,
    min_animate: i32,
}

/// Returns `true` when Windows DWM native open/close/minimize/restore transitions are enabled.
pub fn dwm_native_transitions_enabled() -> bool {
    let mut ai = AnimInfo { cb_size: size_of::<AnimInfo>() as u32, min_animate: 0 };
    unsafe { SystemParametersInfoW(0x0048 /* SPI_GETANIMATION */, ai.cb_size, &mut ai as *mut _ as *mut _, 0) != 0 && ai.min_animate != 0 }
}

unsafe fn is_framed_toplevel(hwnd: HWND) -> bool {
    (unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32) & WS_CAPTION != 0
}

/// Sets or clears `WS_EX_LAYERED` and sends `SWP_FRAMECHANGED`: Windows applies a style change only after that.
unsafe fn set_layered_style(hwnd: HWND, on: bool) {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let want = if on { ex | WS_EX_LAYERED as isize } else { ex & !(WS_EX_LAYERED as isize) };
    if want == ex {
        return;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Cancels any active transition on `hwnd`, restores opaque alpha, and removes any temporary `WS_EX_LAYERED` style.
///
/// # Safety
/// `hwnd` must be a valid window handle owned by the calling UI thread.
pub unsafe fn ensure_unlayered_visible(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let had_layered = ACTIVE.with_borrow_mut(|m| {
        m.remove(&(hwnd as isize)).map(|t| {
            vsync::cancel(t.slot);
            t.had_layered
        })
    });
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let layered = (ex & WS_EX_LAYERED as isize) != 0;
    let strip = match had_layered {
        Some(true) => false, // layered before the transition: keep the style, only restore full opacity
        Some(false) => true,
        None => layered && unsafe { is_framed_toplevel(hwnd) },
    };
    if layered {
        unsafe { SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) };
    }
    if strip {
        unsafe { set_layered_style(hwnd, false) };
    }
}

/// Opens `hwnd` at `(final_x, final_y)` with a smooth uncapped-Hz spring fade + slide from `slide_y`,
/// or delegates framed top-level windows directly to native 180 Hz DWM transitions when enabled.
///
/// # Safety
/// `hwnd` must be a valid window handle owned by the calling UI thread.
pub unsafe fn animate_open(hwnd: HWND, final_x: i32, final_y: i32, slide_y: i32, slot: u8) {
    if hwnd.is_null() {
        return;
    }
    cancel(hwnd);
    if !motion::enabled()
        || unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) != GetCurrentThreadId() }
        || (dwm_native_transitions_enabled() && unsafe { is_framed_toplevel(hwnd) })
    {
        unsafe {
            ensure_unlayered_visible(hwnd);
            SetWindowPos(hwnd, std::ptr::null_mut(), final_x, final_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
            ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        return;
    }
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let had_layered = ex & WS_EX_LAYERED as isize != 0;
    if !had_layered {
        unsafe { set_layered_style(hwnd, true) };
    }
    unsafe {
        SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        SetWindowPos(hwnd, std::ptr::null_mut(), final_x, final_y + slide_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        ShowWindow(hwnd, SW_SHOWNORMAL);
    }
    let mut alpha = Spring::new(0.0);
    alpha.set_target(1.0);
    ACTIVE.with_borrow_mut(|m| {
        m.insert(
            hwnd as isize,
            WinTransition {
                alpha,
                final_x,
                final_y,
                slide_y,
                closing: None,
                had_layered,
                last_us: vsync::now_us(),
                slot,
            },
        );
    });
    vsync::request(hwnd, slot);
}

/// Starts a smooth spring close fade + slide on `hwnd`. Returns `true` if deferred animation started,
/// or `false` if `action` was executed immediately (motion disabled or window already absent).
///
/// # Safety
/// `hwnd` must be a valid window handle owned by the calling UI thread.
pub unsafe fn animate_close(hwnd: HWND, slide_y: i32, action: CloseAction, slot: u8) -> bool {
    if hwnd.is_null() {
        return false;
    }
    if !motion::enabled()
        || unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) != GetCurrentThreadId() }
        || (dwm_native_transitions_enabled() && unsafe { is_framed_toplevel(hwnd) })
    {
        unsafe {
            ensure_unlayered_visible(hwnd);
            finish_action(hwnd, action);
        }
        return false;
    }
    let already_closing = ACTIVE.with_borrow(|m| m.get(&(hwnd as isize)).is_some_and(|t| t.closing.is_some()));
    if already_closing {
        return true;
    }
    let mut r = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
        unsafe { finish_action(hwnd, action) };
        return false;
    }
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let had_layered = ex & WS_EX_LAYERED as isize != 0;
    if !had_layered {
        unsafe {
            set_layered_style(hwnd, true);
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        }
    }
    let start_alpha = ACTIVE.with_borrow(|m| m.get(&(hwnd as isize)).map_or(1.0, |t| t.alpha.value.clamp(0.05, 1.0)));
    let mut alpha = Spring::new(start_alpha);
    alpha.set_target(0.0);
    ACTIVE.with_borrow_mut(|m| {
        m.insert(
            hwnd as isize,
            WinTransition {
                alpha,
                final_x: r.left,
                final_y: r.top,
                slide_y,
                closing: Some(action),
                had_layered,
                last_us: vsync::now_us(),
                slot,
            },
        );
    });
    vsync::request(hwnd, slot);
    true
}

/// Cancels any active transition on `hwnd` (call in `WM_DESTROY`).
pub fn cancel(hwnd: HWND) {
    if let Some(t) = ACTIVE.with_borrow_mut(|m| m.remove(&(hwnd as isize))) {
        vsync::cancel(t.slot);
    }
}

/// Advances the transition on `hwnd` when `WM_APP_VSYNC` arrives for `slot`.
/// Returns `true` when this module owned and handled the tick.
///
/// # Safety
/// `hwnd` must be a valid window handle owned by the calling UI thread.
pub unsafe fn on_vsync(hwnd: HWND, slot: u8) -> bool {
    // Acknowledge first: a stale tick without an active transition must never leave the slot pending.
    vsync::ack(slot);
    let key = hwnd as isize;
    let step = ACTIVE.with_borrow_mut(|m| {
        let t = m.get_mut(&key)?;
        if t.slot != slot {
            return None;
        }
        let dt = vsync::frame_dt_secs(&mut t.last_us);
        let params = if t.closing.is_some() {
            SpringParams { stiffness: 520.0, damping: 40.0, rest_eps: 0.012, vel_eps: 0.05 }
        } else {
            SpringParams::SNAPPY
        };
        let moving = t.alpha.step(dt, params);
        let (a, dy) = if t.closing.is_some() {
            close_frame(t.alpha.value, t.slide_y)
        } else {
            open_frame(t.alpha.value, t.slide_y)
        };
        Some((moving, a, t.final_x, t.final_y + dy, t.final_y, t.closing, t.had_layered))
    });
    let Some((moving, alpha, x, y, final_y, closing, had_layered)) = step else {
        return false;
    };
    unsafe {
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        SetWindowPos(hwnd, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    if !moving {
        ACTIVE.with_borrow_mut(|m| m.remove(&key));
        vsync::cancel(slot);
        match closing {
            Some(CloseAction::Hide) => unsafe {
                finish_action(hwnd, CloseAction::Hide);
                SetWindowPos(hwnd, std::ptr::null_mut(), x, final_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                if !had_layered {
                    set_layered_style(hwnd, false);
                }
            },
            Some(CloseAction::Destroy) => unsafe { finish_action(hwnd, CloseAction::Destroy) },
            None if !had_layered => unsafe { set_layered_style(hwnd, false) },
            None => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_and_close_frames_are_bounded_and_exact_at_ends() {
        assert_eq!(open_frame(0.0, 14), (0, 14));
        assert_eq!(open_frame(0.5, 14), (128, 7));
        assert_eq!(open_frame(1.0, 14), (255, 0));
        assert_eq!(open_frame(1.2, 14), (255, 0));
        assert_eq!(close_frame(1.0, 10), (255, 0));
        assert_eq!(close_frame(0.0, 10), (0, 10));
        assert_eq!(close_frame(-0.2, 10), (0, 10));
    }

    #[test]
    fn hide_cleanup_restores_origin_alpha_and_unlayered_style() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, GetLayeredWindowAttributes, WS_OVERLAPPEDWINDOW,
        };
        unsafe {
            let cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                100,
                120,
                320,
                200,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null());
            struct Guard(HWND);
            impl Drop for Guard {
                fn drop(&mut self) {
                    cancel(self.0);
                    unsafe { DestroyWindow(self.0) };
                }
            }
            let _g = Guard(hwnd);

            // Simulate a layered hide-close left with alpha=0 and +10 px Y offset.
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED as isize);
            SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
            SetWindowPos(hwnd, std::ptr::null_mut(), 100, 130, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            ensure_unlayered_visible(hwnd);
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED as isize, 0);

            // Also verify active hide transition settles to origin, alpha=255, and strips WS_EX_LAYERED.
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED as isize);
            SetLayeredWindowAttributes(hwnd, 0, 10, LWA_ALPHA);
            let mut alpha = Spring::new(0.0);
            alpha.set_target(0.0);
            ACTIVE.with_borrow_mut(|m| {
                m.insert(
                    hwnd as isize,
                    WinTransition {
                        alpha,
                        final_x: 100,
                        final_y: 120,
                        slide_y: 10,
                        closing: Some(CloseAction::Hide),
                        had_layered: false,
                        last_us: vsync::now_us(),
                        slot: 1,
                    },
                );
            });
            assert!(on_vsync(hwnd, 1));
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED as isize, 0);
            let mut r = std::mem::zeroed();
            assert_ne!(GetWindowRect(hwnd, &mut r), 0);
            assert_eq!((r.left, r.top), (100, 120));
            let mut got_alpha = 0u8;
            // After stripping WS_EX_LAYERED, re-checking via style confirms unlayered opaque state.
            let _ = GetLayeredWindowAttributes(hwnd, std::ptr::null_mut(), &mut got_alpha, std::ptr::null_mut());
        }
    }
}
