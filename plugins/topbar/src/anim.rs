//! topbar: easing, hover and press animation, the bar sliding in and out.
//! (split out of main.rs; shares its items through `super::*`).

use super::*;

// Apple-like soft emergence for the Oxid dock (280 ms smooth glide up, 220 ms gentle recede);
// standard taskbar keeps its calm pace.
const DOCK_SHOW_MS: f32 = 280.0;
const DOCK_HIDE_MS: f32 = 220.0;
const BAR_SHOW_MS: f32 = 340.0;
const BAR_HIDE_MS: f32 = 220.0;
// Intentional macOS-like reveal dwell and post-dismiss cooldowns so bottom chat inputs never collide with the dock.
const DOCK_DWELL_MS: u64 = 220;
const DOCK_TYPING_COOLDOWN_MS: u64 = 650;
const DOCK_CLICK_COOLDOWN_MS: u64 = 450;

pub(super) static DOCK_DISMISS_TYPING: AtomicBool = AtomicBool::new(false);

pub(super) fn note_typing_dismiss() {
    DOCK_DISMISS_TYPING.store(true, Relaxed);
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct BarSlide {
    t0: u64,
    p0: f32,
    target: f32,
    show_ms: f32,
    hide_ms: f32,
    last_pos: Option<(i32, i32, u8)>,
}

impl BarSlide {
    fn progress(self, now_us: u64) -> f32 {
        let span = (self.target - self.p0).abs();
        if span <= f32::EPSILON {
            return self.target;
        }
        let dur_us = span * if self.target > self.p0 { self.show_ms } else { self.hide_ms } * 1000.0;
        let t = (now_us.saturating_sub(self.t0) as f32 / dur_us).clamp(0.0, 1.0);
        self.p0 + (self.target - self.p0) * t
    }
}

thread_local! {
    pub(super) static BAR_SLIDE: Cell<Option<BarSlide>> = const { Cell::new(None) };
    pub(super) static PRESS: Cell<(i32, u64)> = const { Cell::new((i32::MIN, 0)) }; // last clicked element and when
}

pub(super) fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        (x + (y - x) * t) as u32
    };
    ch(0) | ch(8) << 8 | ch(16) << 16
}

pub(super) fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn ease_cubic_out(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

pub(super) fn ease_apple_out(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u
}

pub(super) fn ease_out_quint(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u * u
}

/// Hardware `SourceConstantAlpha` (0..=255) paired with the Oxid dock's vertical glide:
/// gently fades in across the first 72% of the rise while the final 28% settles softly into place.
pub(super) fn dock_slide_alpha_for(p: f32, leaning: bool, motion_enabled: bool) -> u8 {
    if leaning || !motion_enabled || p >= 0.72 {
        return 255;
    }
    if p <= 0.0 {
        return 0;
    }
    ((smooth(0.0, 0.72, p) * 255.0).round() as i32).clamp(1, 255) as u8
}

pub(crate) fn dock_slide_alpha() -> u8 {
    dock_slide_alpha_for(BAR_P.get(), leans(), rustdows_common::motion::enabled())
}

/// Monotonic millisecond clock derived from the system-wide hardware QPC clock (`rustdows_common::vsync`).
pub(super) unsafe fn now_ms() -> u64 {
    vsync::now_us() / 1000
}

/// Monotonic microsecond clock shared across all Rustdows processes (zero 1 ms quantization jitter).
pub(super) unsafe fn now_us() -> u64 {
    vsync::now_us()
}

/// Eased 0..1 hover value of one element: glides toward `on` (1) / off (0) instead of jumping. Sets BUSY while it moves,
/// the painter then schedules another VSync frame. With Windows' animation effects off it is there at once.
pub(super) unsafe fn hv(key: i32, on: bool) -> f32 {
    let target = if on { 1.0 } else { 0.0 };
    if !rustdows_common::motion::enabled() {
        return target;
    }
    let now = now_us();
    let v = HV.with_borrow_mut(|m| {
        let e = m.entry(key).or_insert((0.0, now));
        let dt_ms = now.saturating_sub(e.1).min(50_000) as f32 / 1000.0; // a long pause must not make the first frame jump
        e.1 = now;
        let (up, down) = if mac() { (85.0, 150.0) } else { (110.0, 160.0) };
        e.0 = if e.0 < target { (e.0 + dt_ms / up).min(target) } else { (e.0 - dt_ms / down).max(target) };
        e.0
    });
    if v != target {
        BUSY.set(true);
    }
    ease_cubic_out(v)
}

/// Rounded highlight that fades in and out; `from` is the colour it sits on. A click also flashes it in the accent colour.
pub(super) unsafe fn glow(dc: HDC, key: i32, on: bool, r: RECT, from: u32, to: u32, rad: i32) {
    // The notification area is a single selection. Never retain a trail across cells.
    let tray = (TAPP..TAPP + 100).contains(&key);
    let to = if tray || matches!(key, LANG | CLOCK | BELL) { crate::tray::hover::color() } else { to };
    let t = if tray { on as u8 as f32 } else { hv(key, on) };
    let p = if tray && !on { 0.0 } else { press_t(key) };
    if t > 0.01 || p > 0.0 {
        fill(dc, r, mix(mix(from, to, t), pal().accent, 0.5 * p), rad);
    }
}

/// Marks `key` as just clicked / dropped on: its highlight flashes and its icon squeezes for a moment.
pub(super) unsafe fn press(key: i32) {
    PRESS.set((key, now_us()));
}

/// 1.0 right after the click, easing to 0 over 260 ms (keeps the painter running meanwhile). No flash with Windows'
/// animation effects off.
pub(super) unsafe fn press_t(key: i32) -> f32 {
    if !rustdows_common::motion::enabled() {
        return 0.0;
    }
    let (k, t0) = PRESS.get();
    let t = now_us().saturating_sub(t0) as f32 / 260_000.0;
    if k != key || t >= 1.0 {
        return 0.0;
    }
    BUSY.set(true);
    (1.0 - t) * (1.0 - t)
}

/// How far the bar sits below its place: it rises in at start and drops out of the way (and back) when a fullscreen
/// window takes the screen.
pub(super) fn bar_off() -> i32 {
    // the dock decelerates softly into place and glides smoothly away
    if leans() {
        return 0; // it lies down where it stands
    }
    let p = BAR_P.get();
    if mac_dock() {
        let e = ease_apple_out(p);
        ((1.0 - e) * (bar_h() + dock_gap() + sc(10)) as f32).round() as i32
    } else {
        let e = ease_out_quint(p);
        ((1.0 - e) * (bar_h() + dock_gap()) as f32) as i32
    }
}

/// The dock gets out of an app's way by lying down into its notch instead of sliding off the screen (the setting).
/// A fullscreen game or video still makes it slide: nothing of it is to be left there.
fn leans() -> bool {
    shelf::on() && !FULLSCREEN.load(Relaxed)
}

/// How far the dock lies down (0 it stands, 1 flat) when its way out or in is `p` done.
pub(crate) fn lie(p: f32) -> f32 {
    (1.0 - p) * (1.0 - p)
}

/// 0 below `a`, 1 above `b`, smooth between.
pub(crate) fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

thread_local! {
    static SLID_ONCE: Cell<bool> = const { Cell::new(false) }; // the dock has slid in before (it has a frame to show)
    pub(super) static EDGE: Cell<(bool, u64)> = const { Cell::new((false, 0)) }; // (the dock hides where it is now, after this many ms): for edge_watch
    static DOCK_GATE: RefCell<DockRevealGate> = const { RefCell::new(DockRevealGate::new()) };
}

/// Outcome of evaluating the Apple Oxid dock reveal & dismiss gate for one tick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DockGateOutcome {
    Idle,
    KeepOpen,
    DismissNow,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DockGateInput {
    pub pt: (i32, i32),
    pub mon: [i32; 4],
    pub dock_x: i32,
    pub dock_w: i32,
    pub dock_h: i32,
    pub headroom_hit: bool,
    pub bar_p: f32,
    pub scale: f32,
    pub now_ms: u64,
    pub lbtn_down: bool,
    pub typing_dismiss: bool,
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct DockRevealGate {
    edge_since: Option<u64>,
    cooldown_until: u64,
}

impl DockRevealGate {
    pub(super) const fn new() -> Self {
        Self { edge_since: None, cooldown_until: 0 }
    }

    pub(super) fn reset_dwell(&mut self) {
        self.edge_since = None;
    }

    /// Evaluates one poll tick of the Apple Oxid dock gate:
    /// - Hidden (`bar_p <= 0.01`): requires continuous 220 ms dwell inside the narrow bottom-center band
    ///   (`300 px` × `2 px`, scaled) with left mouse button released and outside cooldown.
    /// - Visible (`bar_p > 0.01`): stays open only over the actual dock body (or an actively magnified icon
    ///   in headroom), dismissing immediately on typing or clicking outside the dock.
    pub(super) fn step(&mut self, inp: DockGateInput) -> DockGateOutcome {
        let [ml, mt, mr, mb] = inp.mon;
        let sw = mr - ml;
        let on_mon = inp.pt.0 >= ml && inp.pt.0 <= mr && inp.pt.1 >= mt && inp.pt.1 <= mb;

        if inp.typing_dismiss {
            self.edge_since = None;
            self.cooldown_until = self.cooldown_until.max(inp.now_ms.saturating_add(DOCK_TYPING_COOLDOWN_MS));
            return if inp.bar_p > 0.01 { DockGateOutcome::DismissNow } else { DockGateOutcome::Idle };
        }

        // While a dismiss cooldown is active (just typed or clicked outside), never let a cursor
        // resting over the receding dock cancel the hide animation.
        if inp.now_ms < self.cooldown_until {
            self.edge_since = None;
            return if inp.bar_p > 0.01 { DockGateOutcome::DismissNow } else { DockGateOutcome::Idle };
        }

        if inp.bar_p > 0.01 {
            self.edge_since = None;
            let pad_x = (12.0 * inp.scale).round() as i32;
            let pad_y = (4.0 * inp.scale).round() as i32;
            let left = (inp.dock_x - pad_x).max(ml);
            let right = (inp.dock_x + inp.dock_w + pad_x).min(mr);
            let top = mb - inp.dock_h - pad_y;
            let in_body = on_mon && inp.pt.0 >= left && inp.pt.0 <= right && inp.pt.1 >= top;
            if in_body || inp.headroom_hit {
                DockGateOutcome::KeepOpen
            } else if inp.lbtn_down {
                self.cooldown_until = self.cooldown_until.max(inp.now_ms.saturating_add(DOCK_CLICK_COOLDOWN_MS));
                DockGateOutcome::DismissNow
            } else {
                DockGateOutcome::Idle
            }
        } else {
            if !on_mon || inp.lbtn_down || inp.now_ms < self.cooldown_until {
                self.edge_since = None;
                return DockGateOutcome::Idle;
            }
            let edge_px = (2.0 * inp.scale).round().max(1.0) as i32;
            let cx = ml + sw / 2;
            let half = ((150.0 * inp.scale).round() as i32).min(sw / 2);
            let in_strip = inp.pt.1 >= mb - edge_px && inp.pt.0 >= cx - half && inp.pt.0 <= cx + half;
            if in_strip {
                let since = *self.edge_since.get_or_insert(inp.now_ms);
                if inp.now_ms.saturating_sub(since) >= DOCK_DWELL_MS {
                    DockGateOutcome::KeepOpen
                } else {
                    DockGateOutcome::Idle
                }
            } else {
                self.edge_since = None;
                DockGateOutcome::Idle
            }
        }
    }
}

/// Returns `true` for keys that represent active typing/editing in an app (including Ctrl+V paste and
/// Turkish OEM keys), while ignoring pure modifiers, Win/Alt shortcuts, and function/media keys.
pub(super) fn is_typing_dismiss_key(vk: u32, win: bool, _ctrl: bool, alt: bool) -> bool {
    if win || alt {
        return false;
    }
    matches!(
        vk as u16,
        0x30..=0x39
            | 0x41..=0x5A
            | 0x60..=0x6F
            | 0xBA..=0xC0
            | 0xDB..=0xDF
            | 0xE2
            | VK_SPACE
            | VK_RETURN
            | VK_BACK
            | VK_TAB
            | VK_DELETE
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_HOME
            | VK_END
    )
}

/// Evaluates the shared Oxid dock gate against current pointer/button/typing state.
pub(super) unsafe fn eval_dock_gate(pt: POINT, now: u64, pinned: bool) -> DockGateOutcome {
    let typing = DOCK_DISMISS_TYPING.swap(false, Relaxed);
    if pinned || shelf::under(pt) {
        DOCK_GATE.with_borrow_mut(DockRevealGate::reset_dwell);
        return DockGateOutcome::KeepOpen;
    }
    let mon = crate::barmon::rect();
    let (dx, dw) = bar_x_w();
    let pad = mac::headroom();
    let bar_p = BAR_P.get();
    let lx = pt.x - dx;
    let ly = pt.y - (bar_y() - pad);
    let headroom_hit = bar_p > 0.01 && pad > 0 && lx >= 0 && lx < dw && ly >= pad / 2 && ly < pad && mac::headroom_hit(lx, ly);
    let lbtn_down = GetAsyncKeyState(VK_LBUTTON as i32) < 0;
    DOCK_GATE.with_borrow_mut(|g| {
        g.step(DockGateInput {
            pt: (pt.x, pt.y),
            mon,
            dock_x: dx,
            dock_w: dw,
            dock_h: bar_h() + dock_gap(),
            headroom_hit,
            bar_p,
            scale: display_scale(),
            now_ms: now,
            lbtn_down,
            typing_dismiss: typing,
        })
    })
}

/// The pointer at the screen's bottom-center brings a hidden dock back after an intentional dwell,
/// and typing or clicking outside dismisses it immediately: polled every 10 ms while hiding is active.
pub(super) unsafe fn edge_watch(hwnd: HWND) {
    let (hides, delay) = EDGE.get();
    if !hides || FULLSCREEN.load(Relaxed) {
        KillTimer(hwnd, 44);
        EDGE.set((false, delay)); // fs_update starts it again
        return;
    }
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let now = now_ms();
    let pinned = fly::any_open() || tray_in_use() || thumbs::preview_of() != NONE;
    match eval_dock_gate(pt, now, pinned) {
        DockGateOutcome::KeepOpen => DESK_T.set(now),
        DockGateOutcome::DismissNow => DESK_T.set(now.saturating_sub(delay)),
        DockGateOutcome::Idle => {}
    }
    let desk = now.saturating_sub(DESK_T.get()) >= delay;
    if DESK_HIDE.swap(desk, Relaxed) != desk {
        bar_anim(hwnd);
        bar_step(hwnd); // the first step now, not a timer tick later
    }
}

fn slide_durations() -> (f32, f32) {
    if !rustdows_common::motion::enabled() { return (1.0, 1.0); } // Windows' animation effects off: there at once
    if mac_dock() { (DOCK_SHOW_MS, DOCK_HIDE_MS) } else { (BAR_SHOW_MS, BAR_HIDE_MS) }
}

pub(super) fn bar_target() -> f32 {
    // hides for a fullscreen game or video, and with "auto-hide" on while the pointer is away (never otherwise: not over the desktop,
    // not in any style) — and the macOS dock while it lies over an app that fills the screen (fs_update sets DESK_HIDE for mac::covered)
    if FULLSCREEN.load(Relaxed) || ((i18n::style::autohide() || mac_dock()) && DESK_HIDE.load(Relaxed)) { 0.0 } else { 1.0 }
}

pub(super) fn bar_sliding() -> bool {
    BAR_SLIDE.get().is_some()
}

pub(super) fn should_start_slide(active: Option<BarSlide>, cur: f32, target: f32) -> bool {
    cur != target && !active.is_some_and(|s| s.target == target)
}

unsafe fn finish_bar_slide(hwnd: HWND) {
    BAR_SLIDE.set(None);
    vsync::cancel(vsync::Slot::BarSlide);
    if WIN_DIRTY.get() {
        SetTimer(hwnd, 8, 1, None);
    }
}

pub(super) unsafe fn bar_anim(hwnd: HWND) {
    let target = bar_target();
    let cur = BAR_P.get();
    if !should_start_slide(BAR_SLIDE.get(), cur, target) {
        if cur == target {
            finish_bar_slide(hwnd);
        }
        return;
    }
    let (show_ms, hide_ms) = slide_durations();
    BAR_SLIDE.set(Some(BarSlide { t0: now_us(), p0: cur, target, show_ms, hide_ms, last_pos: None }));
    vsync::request(hwnd, vsync::Slot::BarSlide);
}

pub(super) unsafe fn bar_step(hwnd: HWND) {
    let target = bar_target();
    let now = now_us();
    let Some(mut slide) = BAR_SLIDE.get() else {
        vsync::cancel(vsync::Slot::BarSlide);
        return;
    };
    if slide.target != target {
        let (show_ms, hide_ms) = slide_durations();
        slide = BarSlide { t0: now, p0: BAR_P.get(), target, show_ms, hide_ms, last_pos: slide.last_pos };
    }
    let p = slide.progress(now);
    BAR_P.set(p);
    if mac_dock() {
        // lying down or standing up, as far as it has come (before anything is painted: the first frame leans too)
        liquid::tilt(hwnd, if leans() && rustdows_common::motion::enabled() { lie(p) } else { 0.0 });
    }
    let shown = p > 0.0 && IsWindowVisible(hwnd) == 0;
    if shown {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let (px, py) = bar_pos();
    let pad = mac::headroom();
    let alpha = if mac_dock() && !leans() { dock_slide_alpha() } else { 255 };
    if shown || p == target || slide.last_pos != Some((px, py, alpha)) {
        // on top of the other topmost windows only when it comes back, and never while a fullscreen window is up:
        // raising the bar there knocks it out of fullscreen, which then tries again — the bar flapping in and out
        // for no reason (the flicker reports). Sliding away never raises it.
        let moved_via_ulw = mac_dock() && !leans() && liquid::set_slide_transform(hwnd, px, py - pad, alpha);
        if moved_via_ulw {
            if shown && !FULLSCREEN.load(Relaxed) {
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        } else {
            SetWindowPos(hwnd, HWND_TOPMOST, px, py - pad, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | if shown && !FULLSCREEN.load(Relaxed) { 0 } else { SWP_NOZORDER });
        }
        slide.last_pos = Some((px, py, alpha));
    }
    if shown && mac_dock() && !SLID_ONCE.replace(true) {
        // the first time it has no frame to slide in with: drawn before it moves
        liquid::refresh(hwnd);
        RedrawWindow(hwnd, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
    }
    shelf::update(); // the notch comes as the dock goes
    if mac_dock() && (shown || p == target) {
        mac::corner_place(hwnd); // the desktop corner comes and goes with the dock, not a second later
    }
    if p == target {
        finish_bar_slide(hwnd);
        if p == 1.0 && mac_dock() && i18n::style::bar_opacity() > 0 {
            // It came back over something else than it left: the glass looks at what is behind it again. Only now:
            // looking and bending take 50 ms, which the slide used to wait for before its first step.
            liquid::refresh(hwnd);
        }
        InvalidateRect(hwnd, null(), 0); // a bar first painted off screen got no WM_PAINT: per-pixel it would stay blank
        if p == 0.0 {
            ShowWindow(hwnd, SW_HIDE); // not just moved away: a hidden bar cannot cover a game
            mac::corner_hide();
        }
    } else {
        BAR_SLIDE.set(Some(slide));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_slide_tracks_wall_clock_without_frame_cap_or_reset() {
        let slide = BarSlide { t0: 1_000_000, p0: 0.0, target: 1.0, show_ms: 380.0, hide_ms: 240.0, last_pos: None };
        // A 150 ms DWM stall jumps to the real elapsed ratio rather than clamping dt to 50 ms.
        assert!((slide.progress(1_190_000) - 0.5).abs() < 0.01);
        assert_eq!(slide.progress(1_380_000), 1.0);
        // Re-triggering toward the same target while in flight must not reset t0.
        assert!(!should_start_slide(Some(slide), 0.5, 1.0));
        // Reversing mid-slide restarts from the current progress with proportional remaining duration.
        assert!(should_start_slide(Some(slide), 0.5, 0.0));
        let rev = BarSlide { t0: 2_000_000, p0: 0.5, target: 0.0, show_ms: 380.0, hide_ms: 240.0, last_pos: None };
        assert!((rev.progress(2_060_000) - 0.25).abs() < 0.01);
        assert_eq!(rev.progress(2_120_000), 0.0);
        // The dock keeps its faster timing: in in a fifth of a second, out in a seventh.
        let dock = BarSlide { t0: 1_000_000, p0: 0.0, target: 1.0, show_ms: 200.0, hide_ms: 150.0, last_pos: None };
        assert!((dock.progress(1_100_000) - 0.5).abs() < 0.01);
        assert_eq!(dock.progress(1_200_000), 1.0);
        let dock_out = BarSlide { t0: 2_000_000, p0: 1.0, target: 0.0, show_ms: 200.0, hide_ms: 150.0, last_pos: None };
        assert!((dock_out.progress(2_075_000) - 0.5).abs() < 0.01);
        assert_eq!(dock_out.progress(2_150_000), 0.0);
    }

    #[test]
    fn now_ms_is_monotonic_and_non_zero() {
        let a = unsafe { now_ms() };
        let b = unsafe { now_ms() };
        let u1 = unsafe { now_us() };
        let u2 = unsafe { now_us() };
        assert!(a >= 1);
        assert!(b >= a);
        assert!(u1 >= 1);
        assert!(u2 >= u1);
    }

    #[test]
    fn dock_center_trigger_ignores_corners_and_opens_on_center() {
        let mut gate = DockRevealGate::new();
        // Bottom-left & bottom-right corners never trigger, even after 500 ms.
        assert_eq!(gate.step(sample_input((50, 1079), 0.0, 1000)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((50, 1079), 0.0, 1500)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((1890, 1079), 0.0, 2000)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((1890, 1079), 0.0, 2500)), DockGateOutcome::Idle);
        // Bottom-center reveals cleanly after intentional 220 ms dwell.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 3000)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 3220)), DockGateOutcome::KeepOpen);
        // Visible dock stays open across dock body; corners & upper app area dismiss it.
        assert_eq!(gate.step(sample_input((380, 1050), 1.0, 3300)), DockGateOutcome::KeepOpen);
        assert_eq!(gate.step(sample_input((100, 1050), 1.0, 3350)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 900), 1.0, 3400)), DockGateOutcome::Idle);
    }

    #[test]
    fn apple_slide_alpha_ramps_smoothly_to_opaque() {
        assert_eq!(dock_slide_alpha_for(0.0, false, true), 0);
        let mid = dock_slide_alpha_for(0.36, false, true);
        assert!((110..=145).contains(&mid), "mid alpha={mid}");
        assert_eq!(dock_slide_alpha_for(0.75, false, true), 255);
        assert_eq!(dock_slide_alpha_for(1.0, false, true), 255);
        assert_eq!(dock_slide_alpha_for(0.2, false, false), 255);
        assert_eq!(dock_slide_alpha_for(0.2, true, true), 255);
    }

    fn sample_input(pt: (i32, i32), bar_p: f32, now_ms: u64) -> DockGateInput {
        DockGateInput {
            pt,
            mon: [0, 0, 1920, 1080],
            dock_x: 360,
            dock_w: 1200,
            dock_h: 51,
            headroom_hit: false,
            bar_p,
            scale: 1.0,
            now_ms,
            lbtn_down: false,
            typing_dismiss: false,
        }
    }

    #[test]
    fn dock_reveal_gate_rejects_brief_overshoot_and_requires_220ms_center_dwell() {
        let mut gate = DockRevealGate::new();
        // Touching bottom-center briefly (overshooting while clicking Discord input) must NOT open.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1000)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1180)), DockGateOutcome::Idle);
        // Pulling back up to chat box resets dwell completely.
        assert_eq!(gate.step(sample_input((960, 1045), 0.0, 1200)), DockGateOutcome::Idle);
        // Returning needs a fresh 220 ms dwell.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1300)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1510)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1520)), DockGateOutcome::KeepOpen);
    }

    #[test]
    fn dock_reveal_gate_narrows_center_band_and_ignores_drag_selection() {
        let mut gate = DockRevealGate::new();
        // Outside narrow 300px center band (|x - 960| > 150) must never reveal even after 500 ms.
        assert_eq!(gate.step(sample_input((700, 1079), 0.0, 1000)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((700, 1079), 0.0, 1600)), DockGateOutcome::Idle);
        // Inside narrow center band while dragging (left button held) must NOT reveal.
        let mut drag = sample_input((960, 1079), 0.0, 2000);
        drag.lbtn_down = true;
        assert_eq!(gate.step(drag), DockGateOutcome::Idle);
        drag.now_ms = 2400;
        assert_eq!(gate.step(drag), DockGateOutcome::Idle);
    }

    #[test]
    fn dock_reveal_gate_keeps_visible_hitbox_tight_and_dismisses_on_outside_click() {
        let mut gate = DockRevealGate::new();
        // Message input area above actual dock body (y=1010, headroom_hit=false) must NOT trap dock open.
        assert_eq!(gate.step(sample_input((960, 1010), 1.0, 1000)), DockGateOutcome::Idle);
        // Hovering an actively magnified icon in headroom DOES keep dock open.
        let mut mag = sample_input((960, 1010), 1.0, 1010);
        mag.headroom_hit = true;
        assert_eq!(gate.step(mag), DockGateOutcome::KeepOpen);
        // Clicking inside the dock body keeps it open (clicking a dock app icon).
        let mut click_in = sample_input((960, 1055), 1.0, 1020);
        click_in.lbtn_down = true;
        assert_eq!(gate.step(click_in), DockGateOutcome::KeepOpen);
        // Clicking outside the dock body (e.g. Discord message input) dismisses immediately with 450 ms cooldown.
        let mut click_out = sample_input((960, 1010), 1.0, 1030);
        click_out.lbtn_down = true;
        assert_eq!(gate.step(click_out), DockGateOutcome::DismissNow);
        // During 450 ms cooldown, resting at bottom-center cannot re-open.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1100)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1470)), DockGateOutcome::Idle);
        // After cooldown (1030 + 450 = 1480) + 220 ms fresh dwell -> opens cleanly.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1480)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 1700)), DockGateOutcome::KeepOpen);
    }

    #[test]
    fn dock_reveal_gate_dismisses_immediately_on_typing_with_650ms_cooldown() {
        let mut gate = DockRevealGate::new();
        // Typing while dock is visible over a chat app dismisses immediately, even if cursor is on the dock.
        let mut typing = sample_input((960, 1060), 1.0, 2000);
        typing.typing_dismiss = true;
        assert_eq!(gate.step(typing), DockGateOutcome::DismissNow);
        // Cooldown lasts 650 ms (until 2650 ms), suppressing re-reveal at bottom-center.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 2200)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 2640)), DockGateOutcome::Idle);
        // After cooldown expires (2650 ms), a fresh 220 ms dwell reveals again.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 2650)), DockGateOutcome::Idle);
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 2870)), DockGateOutcome::KeepOpen);
    }

    #[test]
    fn dock_reveal_gate_finishes_hide_during_cooldown_even_when_cursor_stays_on_dock() {
        let mut gate = DockRevealGate::new();
        let mut typing = sample_input((960, 1079), 1.0, 2000);
        typing.typing_dismiss = true;
        assert_eq!(gate.step(typing), DockGateOutcome::DismissNow);
        // 10 ms later, dock is mid-slide (bar_p = 0.95) and cursor NEVER moved off the dock:
        // cooldown MUST keep returning DismissNow instead of reversing into KeepOpen!
        assert_eq!(gate.step(sample_input((960, 1079), 0.95, 2010)), DockGateOutcome::DismissNow);
        assert_eq!(gate.step(sample_input((960, 1079), 0.40, 2120)), DockGateOutcome::DismissNow);
        // Once fully hidden (bar_p = 0.0), cooldown holds Idle until 2650 ms.
        assert_eq!(gate.step(sample_input((960, 1079), 0.0, 2230)), DockGateOutcome::Idle);
    }

    #[test]
    fn typing_dismiss_key_matches_text_editing_and_ignores_modifiers_or_win_shortcuts() {
        assert!(is_typing_dismiss_key(b'A' as u32, false, false, false));
        assert!(is_typing_dismiss_key(VK_SPACE as u32, false, false, false));
        assert!(is_typing_dismiss_key(VK_RETURN as u32, false, false, false));
        assert!(is_typing_dismiss_key(VK_BACK as u32, false, false, false));
        assert!(is_typing_dismiss_key(b'V' as u32, false, true, false)); // Ctrl+V paste in chat
        assert!(!is_typing_dismiss_key(VK_LWIN as u32, true, false, false));
        assert!(!is_typing_dismiss_key(VK_TAB as u32, true, false, false)); // Win+Tab
        assert!(!is_typing_dismiss_key(VK_TAB as u32, false, false, true)); // Alt+Tab
        assert!(!is_typing_dismiss_key(VK_SHIFT as u32, false, false, false));
        assert!(!is_typing_dismiss_key(VK_F5 as u32, false, false, false));
    }
}
