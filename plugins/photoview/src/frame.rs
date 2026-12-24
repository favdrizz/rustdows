use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::{Dwm::{DwmSetWindowAttribute, DWMWA_COLOR_DEFAULT, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR}, Gdi::{RedrawWindow, RDW_FRAME, RDW_INVALIDATE}},
    UI::{Accessibility::{HIGHCONTRASTW, HCF_HIGHCONTRASTON}, WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW}},
};

/// The viewer keeps a neutral canvas for photos; the native frame follows Rustdows with a neutral hairline border.
pub(super) fn apply(hwnd: HWND) {
    let mut contrast = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    let high_contrast = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, contrast.cbSize, (&raw mut contrast).cast(), 0) } != 0
        && contrast.dwFlags & HCF_HIGHCONTRASTON != 0;
    if high_contrast {
        let set = |attr: i32, value: u32| unsafe { DwmSetWindowAttribute(hwnd, attr as u32, (&raw const value).cast(), size_of::<u32>() as u32) };
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, 0);
        set(DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT);
        set(DWMWA_TEXT_COLOR, DWMWA_COLOR_DEFAULT);
    } else {
        unsafe { rustdows_common::style::apply_window_frame(hwnd, None) };
    }
}

pub(super) fn refresh(hwnd: HWND) {
    rustdows_common::style::reload();
    apply(hwnd);
    unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_FRAME | RDW_INVALIDATE) };
}
