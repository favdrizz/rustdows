//! Motion: windows rise and fade in, button hover fades. Frames follow the display's hardware VSync
//! (`rustdows_common::vsync`): no fixed 10 ms timer, so easing runs at the real refresh cadence.
//! All off when Windows' "animation effects" is off.
use crate::gui::*;
use rustdows_common::{motion, vsync};
use std::{cell::RefCell, collections::HashMap};
use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow};

const OPEN_MS: f32 = 220.0;
const HOVER_MS: f32 = 140.0;

/// VSync slots 8..24 belong to wintools' own animated windows (one slot per top-level window).
const SLOT_BASE: u8 = 8;
const SLOT_COUNT: usize = 16;

#[derive(Clone, Copy)]
struct Slot {
    root: isize,
    hold_until: u64, // µs: inside a window's own animation (the notification centre's switch)
}

const EMPTY_SLOT: Slot = Slot { root: 0, hold_until: 0 };

thread_local! {
    static SLOTS: RefCell<[Slot; SLOT_COUNT]> = const { RefCell::new([EMPTY_SLOT; SLOT_COUNT]) };
    static OPENING: RefCell<HashMap<isize, (u64, i32, i32)>> = RefCell::new(HashMap::new()); // start (µs; 0 = waits for the first paint), final x, y
    static HOVER: RefCell<HashMap<isize, Hover>> = RefCell::new(HashMap::new());
}

struct Hover {
    level: f32,
    target: f32,
    last_us: u64,
    root: isize,
}

/// The shared switch (windows' "animation effects"), cache included.
pub fn enabled() -> bool {
    motion::enabled()
}

/// Fast start, soft landing.
pub fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Colour between two COLORREFs.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    (0..3).fold(0, |c, i| {
        let (x, y) = (((a >> (8 * i)) & 255) as f32, ((b >> (8 * i)) & 255) as f32);
        c | (((x + (y - x) * t).round() as u32) << (8 * i))
    })
}

fn alpha(h: HWND, a: u8) {
    unsafe { SetLayeredWindowAttributes(h, 0, a, LWA_ALPHA) };
}

/// The slot in the wintools animation range that `wp` names, if any.
pub fn slot_from_wparam(wp: usize) -> Option<u8> {
    let lo = SLOT_BASE as usize;
    (lo..lo + SLOT_COUNT).contains(&wp).then_some(wp as u8)
}

fn ensure_slot(root: isize) -> Option<u8> {
    SLOTS.with_borrow_mut(|tab| {
        if let Some(i) = tab.iter().position(|s| s.root == root) {
            return Some(SLOT_BASE + i as u8);
        }
        let i = tab.iter().position(|s| s.root == 0)?;
        tab[i].root = root;
        Some(SLOT_BASE + i as u8)
    })
}

fn release_slot(root: isize) {
    let slot = SLOTS.with_borrow_mut(|tab| {
        let i = tab.iter().position(|s| s.root == root)?;
        tab[i] = EMPTY_SLOT;
        Some(SLOT_BASE + i as u8)
    });
    if let Some(s) = slot {
        vsync::cancel(s);
    }
}

/// `true` while `root` has an open, hover or held animation that still needs VSync frames.
fn moving(root: isize, now: u64) -> bool {
    OPENING.with_borrow(|m| m.contains_key(&root))
        || HOVER.with_borrow(|m| m.values().any(|v| v.root == root && v.level != v.target))
        || SLOTS.with_borrow(|tab| tab.iter().any(|s| s.root == root && now < s.hold_until))
}

/// Starts the opening clock once the window has painted its first frame: a slow first paint must
/// not eat the easing, the window would jump from almost invisible to whole.
pub fn painted(h: HWND) {
    let key = h as isize;
    let now = vsync::now_us();
    OPENING.with_borrow_mut(|m| {
        if let Some(v) = m.get_mut(&key) {
            if v.0 == 0 {
                v.0 = now;
            }
        }
    });
}

/// Binds a free VSync slot to `root` and starts requesting frames for it.
pub fn bind(root: HWND) -> Option<u8> {
    let slot = ensure_slot(root as isize)?;
    vsync::request(root, slot);
    Some(slot)
}

/// Keeps `root`'s frames coming for `ms` while the window runs its own animation on them.
pub fn hold(root: HWND, ms: f32) {
    let until = vsync::now_us() + (ms * 1000.0) as u64;
    SLOTS.with_borrow_mut(|tab| {
        if let Some(s) = tab.iter_mut().find(|s| s.root == root as isize) {
            s.hold_until = until;
        }
    });
}

/// Drops `root`'s frame requests unless an easing of this module still runs on it (the window's own
/// animation ended).
pub fn unbind(root: HWND) {
    let key = root as isize;
    SLOTS.with_borrow_mut(|tab| {
        if let Some(s) = tab.iter_mut().find(|s| s.root == key) {
            s.hold_until = 0;
        }
    });
    if !moving(key, vsync::now_us()) {
        release_slot(key);
    }
}

/// The window is gone: forget its animation state and release its VSync slot.
pub fn forget(root: HWND) {
    let key = root as isize;
    OPENING.with_borrow_mut(|m| {
        m.remove(&key);
    });
    HOVER.with_borrow_mut(|m| m.retain(|_, v| v.root != key));
    release_slot(key);
}

#[allow(non_snake_case)]
unsafe fn RedrawWindow_(h: HWND) {
    unsafe {
        RedrawWindow(
            h,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME,
        )
    };
}

/// Makes a plain window again: video and caret draw faster without `WS_EX_LAYERED`.
unsafe fn drop_layered(h: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        if (ex & WS_EX_LAYERED as isize) != 0 {
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !(WS_EX_LAYERED as isize));
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// Handles a `WM_APP_VSYNC` tick for a wintools animation slot. Returns `true` when the window's
/// open/hover easing owns the tick; otherwise the message goes on to the window's own procedure.
pub unsafe fn on_vsync(h: HWND, wp: usize) -> bool {
    let Some(slot) = slot_from_wparam(wp) else { return false };
    let root = h as isize;
    if !moving(root, vsync::now_us()) {
        return false;
    }
    vsync::ack(slot);
    unsafe { step_window(h) };
    if !moving(root, vsync::now_us()) {
        release_slot(root);
    }
    true
}

/// Advances the opening and hover easings of `h`.
unsafe fn step_window(h: HWND) {
    let now = vsync::now_us();
    let key = h as isize;

    let finished = OPENING.with_borrow_mut(|m| {
        let Some(v) = m.get_mut(&key) else { return false };
        let (start, x, y) = *v;
        if start == 0 {
            return false; // not painted yet: stay hidden until `painted` starts the clock
        }
        let t = ease(now.saturating_sub(start) as f32 / 1000.0 / OPEN_MS);
        alpha(h, (t * 255.0) as u8);
        unsafe {
            SetWindowPos(h, std::ptr::null_mut(), x, y + ((1.0 - t) * px(18) as f32) as i32, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        if t >= 1.0 {
            m.remove(&key);
            true
        } else {
            false
        }
    });
    if finished {
        unsafe {
            drop_layered(h);
            RedrawWindow_(h);
        }
    }

    HOVER.with_borrow_mut(|m| {
        m.retain(|&hk, v| {
            if v.root != key {
                return true;
            }
            let ctrl = hk as HWND;
            if unsafe { IsWindow(ctrl) } == 0 {
                return false;
            }
            let step = now.saturating_sub(v.last_us) as f32 / 1000.0 / HOVER_MS;
            v.last_us = now;
            let level = if v.target > v.level { (v.level + step).min(v.target) } else { (v.level - step).max(v.target) };
            if level != v.level {
                v.level = level;
                unsafe { InvalidateRect(ctrl, std::ptr::null(), 0) };
            }
            true
        });
    });
}

/// Call just before the window is shown.
pub fn open(h: HWND) {
    if !enabled() {
        return;
    }
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetWindowRect(h, &mut r);
        SetWindowLongPtrW(h, GWL_EXSTYLE, GetWindowLongPtrW(h, GWL_EXSTYLE) | WS_EX_LAYERED as isize);
    }
    alpha(h, 0);
    let key = h as isize;
    OPENING.with_borrow_mut(|m| m.insert(key, (0, r.left, r.top))); // 0 = clock starts on the first frame
    if bind(h).is_none() {
        // No free slot (16 animation windows at once): show it whole, never leave it invisible.
        OPENING.with_borrow_mut(|m| m.remove(&key));
        alpha(h, 255);
        unsafe { drop_layered(h) };
    }
}

/// The hover level 0..1 of a control, moving towards `hot`.
pub fn hover(h: HWND, hot: bool) -> f32 {
    let target = if hot { 1.0 } else { 0.0 };
    if !enabled() {
        return target;
    }
    let now = vsync::now_us();
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    let (level, started) = HOVER.with_borrow_mut(|m| {
        let v = m.entry(h as isize).or_insert(Hover { level: 0.0, target: 0.0, last_us: now, root: root as isize });
        let started = v.target != target;
        if started {
            v.target = target;
            v.last_us = now;
            v.root = root as isize;
        }
        (v.level, started)
    });
    if started && (root.is_null() || bind(root).is_none()) {
        // No free slot: jump straight to the target instead of leaving the control dimmed.
        HOVER.with_borrow_mut(|m| {
            if let Some(v) = m.get_mut(&(h as isize)) {
                v.level = target;
            }
        });
        return target;
    }
    level
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_slots_stay_inside_the_wintools_range() {
        assert_eq!(slot_from_wparam(7), None);
        assert_eq!(slot_from_wparam(8), Some(8));
        assert_eq!(slot_from_wparam(23), Some(23));
        assert_eq!(slot_from_wparam(24), None);
    }

    #[test]
    fn ease_and_mix_are_bounded() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert_eq!(ease(2.0), 1.0);
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.5), 0x808080);
        assert_eq!(mix(0x112233, 0x112233, 0.7), 0x112233);
    }
}
