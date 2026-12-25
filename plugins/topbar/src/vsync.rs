//! Typed `topbar` slot wrapper over `rustdows_common::vsync` (uncapped native `DwmFlush()` cadence).

pub(crate) use rustdows_common::vsync::{
    WM_APP_VSYNC, current_frame, exp_decay_factor, frame_dt_secs, now_us, stop, update_refresh_hz,
};

use windows_sys::Win32::Foundation::HWND;

/// Dedicated animation slots so concurrent windows never collide or cancel each other.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    BarPaint = 0,
    BarSlide = 1,
    FlyAnim = 2,
    FlyGhost = 3,
    FlyPaint = 4,
    Island = 5,
    Popups = 6,
    Shelf = 7,
    Clip = 8,
    Settings = 9,
    SecondBar = 10,
    DockMag = 11,
    WinAnim = 12,
    SnapView = 13,
    Switcher = 14,
    Preview = 15,
    LiquidFade = 16,
    ShelfFade = 17,
    ShotFade = 18,
    TaskView = 19,
}

impl Slot {
    pub(crate) fn from_wparam(wp: usize) -> Option<Self> {
        match wp {
            0 => Some(Self::BarPaint),
            1 => Some(Self::BarSlide),
            2 => Some(Self::FlyAnim),
            3 => Some(Self::FlyGhost),
            4 => Some(Self::FlyPaint),
            5 => Some(Self::Island),
            6 => Some(Self::Popups),
            7 => Some(Self::Shelf),
            8 => Some(Self::Clip),
            9 => Some(Self::Settings),
            10 => Some(Self::SecondBar),
            11 => Some(Self::DockMag),
            12 => Some(Self::WinAnim),
            13 => Some(Self::SnapView),
            14 => Some(Self::Switcher),
            15 => Some(Self::Preview),
            16 => Some(Self::LiquidFade),
            17 => Some(Self::ShelfFade),
            18 => Some(Self::ShotFade),
            19 => Some(Self::TaskView),
            _ => None,
        }
    }
}

pub(crate) fn request(hwnd: HWND, slot: Slot) {
    rustdows_common::vsync::request(hwnd, slot as u8);
}

pub(crate) fn cancel(slot: Slot) {
    rustdows_common::vsync::cancel(slot as u8);
}

pub(crate) fn ack(slot: Slot) {
    rustdows_common::vsync::ack(slot as u8);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_round_trips_through_wparam() {
        for slot in [
            Slot::BarPaint,
            Slot::BarSlide,
            Slot::FlyAnim,
            Slot::FlyGhost,
            Slot::FlyPaint,
            Slot::Island,
            Slot::Popups,
            Slot::Shelf,
            Slot::Clip,
            Slot::Settings,
            Slot::SecondBar,
            Slot::DockMag,
            Slot::WinAnim,
            Slot::SnapView,
            Slot::Switcher,
            Slot::Preview,
            Slot::LiquidFade,
            Slot::ShelfFade,
            Slot::ShotFade,
            Slot::TaskView,
        ] {
            assert_eq!(Slot::from_wparam(slot as usize), Some(slot));
        }
        assert_eq!(Slot::from_wparam(20), None);
    }
}
