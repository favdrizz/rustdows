//! Bringing our own popup (Start, the search card) to the front with the keyboard focus. Windows refuses the foreground to a
//! process that did not get the last input: the popup then shows, but typing goes to the old window (#72). Used by topbar
//! and rs-launcher; call it on the thread that owns `h`.
//!
//! The trick used to be synthetic input: tap Alt with `SendInput`, which makes Windows treat us as the last-input process and
//! let `SetForegroundWindow` through. That keystroke lands in whichever window is in front at that moment, and Chromium-based
//! apps (Edge, Chrome, installed web apps) switch into their menu / keyboard-capture state on it. Combined with the
//! asynchronous activation `SwitchToThisWindow` performs, the injected Alt arrived while the restored window was not ready for
//! input, and Edge hung. Nothing here injects keys any more: when sharing the input queue is not enough, the window asks for
//! the foreground from inside its own message loop (`WM_FORCE`), which Windows grants without any keystroke.
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::{AttachThreadInput, GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{SetActiveWindow, SetFocus},
        WindowsAndMessaging::{
            AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow,
            GetWindowThreadProcessId, IsIconic, SMTO_ABORTIFHUNG, SW_RESTORE,
            SendMessageTimeoutW, SetForegroundWindow, ShowWindow, SwitchToThisWindow,
        },
    },
};

/// Sent to a window of ours: take the foreground from inside its own message loop. Only our own windows understand it.
pub const WM_FORCE: u32 = 0x0400 + 0x51; // WM_APP + 0x51

pub fn force(h: HWND) {
    if h.is_null() {
        return;
    }
    unsafe {
        // a click on our own window already gives us the right; attaching while its button is down would hand it back
        let _ = AllowSetForegroundWindow(u32::MAX);
        if SetForegroundWindow(h) != 0 && GetForegroundWindow() == h {
            SetActiveWindow(h);
            SetFocus(h);
            return;
        }
        let me = GetCurrentThreadId();
        // 1) share the input queue of the foreground thread for a moment: while attached we may set the foreground
        let ft = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        let attach = ft != 0 && ft != me && AttachThreadInput(me, ft, 1) != 0;
        BringWindowToTop(h);
        SetForegroundWindow(h);
        SetActiveWindow(h);
        SetFocus(h);
        if attach {
            AttachThreadInput(me, ft, 0);
        }
        if GetForegroundWindow() == h {
            SetFocus(h); // detaching drops this thread's keyboard focus; without it the window gets no typing
            return;
        }
        // 2) still not in front (an elevated window, a fullscreen app): a window of ours asks for it itself
        if GetWindowThreadProcessId(h, std::ptr::null_mut()) == me {
            let mut r: usize = 0;
            SendMessageTimeoutW(h, WM_FORCE, 0, 0, SMTO_ABORTIFHUNG, 60, &mut r);
        }
        SetFocus(h);
    }
}

/// Restores a minimized window and brings it to the front. `SwitchToThisWindow` is what Alt+Tab uses: it activates and
/// restores in one step, but it returns before the window is actually in front, so the caller used to follow it with
/// `force()` at once. Here the restore is confirmed first, and `force` is only the fallback for a window that stays behind.
pub fn force_restore(h: HWND) {
    if h.is_null() {
        return;
    }
    unsafe {
        SwitchToThisWindow(h, 1);
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        // Wait briefly for asynchronous activation before falling back to foreground attachment.
        for _ in 0..6 {
            if GetForegroundWindow() == h {
                SetFocus(h);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        force(h);
    }
}

/// `force_restore` without the wait: the restore and the activation are left to land on their own, and `force` only
/// steps in at once when the window stayed behind. For a caller that cannot put its thread to sleep for up to
/// ~24 ms — the bar while a drag rests on one of its buttons (#265): the app has to come up that instant.
pub fn force_restore_async(h: HWND) {
    if h.is_null() {
        return;
    }
    unsafe {
        SwitchToThisWindow(h, 1);
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        if GetForegroundWindow() != h {
            force(h);
        }
    }
}

/// The receiving side of `WM_FORCE`, for a window proc: take the foreground, then let the caller continue.
pub fn take_foreground(h: HWND) {
    unsafe {
        BringWindowToTop(h);
        SetForegroundWindow(h);
        SetActiveWindow(h);
        SetFocus(h);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wm_force_is_a_private_message() {
        assert_eq!(super::WM_FORCE, 0x0451);
    }
}
