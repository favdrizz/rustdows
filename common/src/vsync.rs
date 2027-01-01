//! Zero-idle-CPU uncapped display-synchronized frame pacer backed by native `DwmFlush()`
//! and system-wide hardware `QueryPerformanceCounter` + `DwmGetCompositionTimingInfo`.
//!
//! Never imposes an artificial 60 Hz or 180 Hz ceiling: wakes directly at the compositor's real
//! refresh cadence (180 / 240 / 360 / 540+ Hz) while sharing one hardware VBlank timeline across
//! every Rustdows process and parking completely on a `Condvar` when all animation slots are idle.

use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Graphics::{
        Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
        Gdi::{
            DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
            MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
        },
    },
    System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE,
        SetWaitableTimer, WaitForSingleObject,
    },
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(lp_performance_count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(lp_frequency: *mut i64) -> i32;
}

/// Posted to a registered window when a display VSync tick fires (`wp` = slot id `0..SLOT_COUNT`,
/// `lp` = low 31 bits of DWM `cRefresh` frame id).
/// Uses `WM_APP + 95` to stay clear of plugin-local `WM_APP` messages.
pub const WM_APP_VSYNC: u32 = WM_APP + 95;

/// Maximum concurrent animation slots per process.
pub const SLOT_COUNT: usize = 24;

static QPC_FREQ: OnceLock<u64> = OnceLock::new();

fn qpc_freq() -> u64 {
    *QPC_FREQ.get_or_init(|| {
        let mut f = 0i64;
        if unsafe { QueryPerformanceFrequency(&mut f) } != 0 && f > 0 {
            f as u64
        } else {
            0
        }
    })
}

/// Converts raw QPC ticks to microseconds using `u128` arithmetic (no overflow).
pub fn qpc_to_us(qpc: u64, freq: u64) -> u64 {
    if freq == 0 {
        0
    } else {
        ((qpc as u128).saturating_mul(1_000_000) / freq as u128) as u64
    }
}

/// System-wide hardware monotonic microsecond clock backed directly by `QueryPerformanceCounter`.
/// Identical across every Rustdows process so animations share one physical clock.
pub fn now_us() -> u64 {
    let freq = qpc_freq();
    let mut counter = 0i64;
    if freq > 0 && unsafe { QueryPerformanceCounter(&mut counter) } != 0 && counter >= 0 {
        qpc_to_us(counter as u64, freq).max(1)
    } else {
        static FALLBACK_EPOCH: OnceLock<Instant> = OnceLock::new();
        1 + FALLBACK_EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
    }
}

/// Latest hardware DWM VBlank snapshot shared across all slots in this process.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FrameSnapshot {
    pub frame_id: u64,
    pub vblank_us: u64,
    pub period_us: u64,
}

/// Computes a clamped delta-time in seconds anchored to DWM's `vblank_us` when fresh,
/// falling back cleanly to `now_us` when the snapshot is stale or absent.
pub fn compute_frame_dt(now_us: u64, vblank_us: u64, period_us: u64, last_us: &mut u64) -> f32 {
    let sample_us = if vblank_us > 0 && now_us.abs_diff(vblank_us) <= 50_000 {
        vblank_us
    } else {
        now_us
    };
    let prev = *last_us;
    if prev == 0 {
        *last_us = sample_us;
        let p = if period_us > 0 { period_us } else { 5_555 };
        return (p as f32 / 1_000_000.0).clamp(0.000_2, 0.016_7);
    }
    if sample_us <= prev {
        // Two callbacks landed on the same VBlank: advance with now_us or tiny safe step.
        if now_us > prev {
            *last_us = now_us;
            return (now_us.saturating_sub(prev) as f32 / 1_000_000.0).clamp(0.000_1, 0.05);
        }
        return 0.000_2;
    }
    *last_us = sample_us;
    (sample_us.saturating_sub(prev) as f32 / 1_000_000.0).clamp(0.000_1, 0.05)
}

/// Returns a VBlank-phase-locked `dt` in seconds using the latest DWM composition timing info.
pub fn frame_dt_secs(last_us: &mut u64) -> f32 {
    let snap = current_frame();
    compute_frame_dt(now_us(), snap.vblank_us, snap.period_us, last_us)
}

/// Frame-rate-independent exponential smoothing factor matching `cur + (target - cur) * k`.
/// A rate of `21.4` reproduces a 60 Hz per-frame factor of `0.30` (`1 - exp(-21.4 / 60) ≈ 0.30`).
pub fn exp_decay_factor(rate_per_sec: f32, dt_secs: f32) -> f32 {
    1.0 - (-rate_per_sec * dt_secs.clamp(0.0, 0.1)).exp()
}

/// Microsecond frame interval for fallback timing when `DwmFlush()` is unavailable.
/// No artificial 180 Hz or 360 Hz upper cap; floors at 30 Hz minimum and 200 µs safety guard (5000 Hz).
pub fn refresh_interval_us(hz: u32) -> u64 {
    (1_000_000u64 / hz.max(30) as u64).max(200)
}

/// Detects RDP, asleep displays, or disabled DWM where `DwmFlush()` returns instantaneously.
/// Threshold of `200 µs` allows native `DwmFlush()` directly up to ~5000 Hz displays.
pub fn should_fallback_from_flush(elapsed_us: u64) -> bool {
    elapsed_us < 200
}

struct SlotState {
    hwnd: AtomicIsize,
    active: AtomicBool,
    pending: AtomicBool,
}

impl SlotState {
    const fn new() -> Self {
        Self {
            hwnd: AtomicIsize::new(0),
            active: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        }
    }
}

pub struct Pacer {
    slots: [SlotState; SLOT_COUNT],
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
    stop: AtomicBool,
    refresh_hz: AtomicU32,
    frame_id: AtomicU64,
    vblank_us: AtomicU64,
    period_us: AtomicU64,
    thread: Mutex<Option<JoinHandle<()>>>,
}

static PACER: OnceLock<Pacer> = OnceLock::new();

impl Pacer {
    fn new() -> Self {
        Self {
            slots: [const { SlotState::new() }; SLOT_COUNT],
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
            stop: AtomicBool::new(false),
            refresh_hz: AtomicU32::new(60),
            frame_id: AtomicU64::new(0),
            vblank_us: AtomicU64::new(0),
            period_us: AtomicU64::new(0),
            thread: Mutex::new(None),
        }
    }

    fn record_request(&self, hwnd: HWND, slot: u8) -> (bool, bool) {
        let s = &self.slots[slot as usize];
        let prev = s.hwnd.swap(hwnd as isize, Ordering::AcqRel);
        let was_active = s.active.swap(true, Ordering::AcqRel);
        let changed = !was_active || prev != hwnd as isize;
        if changed {
            // Drop any stale pending flag left by a destroyed/previous window so the new hwnd ticks immediately.
            s.pending.store(false, Ordering::Release);
        }
        (changed, was_active)
    }

    pub fn any_active(&self) -> bool {
        self.slots.iter().any(|s| s.active.load(Ordering::Acquire))
    }

    fn ensure_thread(&'static self) {
        let mut guard = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() || self.stop.load(Ordering::Acquire) {
            return;
        }
        let handle = thread::Builder::new()
            .name("rustdows-vsync".into())
            .spawn(move || self.run_loop());
        if let Ok(h) = handle {
            *guard = Some(h);
        }
    }

    fn wake(&self) {
        if let Ok(mut woken) = self.wake_lock.lock() {
            *woken = true;
            self.wake_cv.notify_one();
        }
    }

    fn run_loop(&'static self) {
        const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
        let timer: HANDLE = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        let wait_fallback = |us: u64| {
            if !timer.is_null() {
                let due: i64 = -((us as i64) * 10);
                let ok = unsafe {
                    SetWaitableTimer(timer, &due, 0, None, std::ptr::null::<c_void>(), 0) != 0
                };
                if ok {
                    unsafe { WaitForSingleObject(timer, INFINITE) };
                    return;
                }
            }
            thread::sleep(Duration::from_micros(us));
        };

        while !self.stop.load(Ordering::Acquire) {
            if !self.any_active() {
                let mut woken = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
                while !self.any_active() && !self.stop.load(Ordering::Acquire) {
                    *woken = false;
                    woken = self.wake_cv.wait(woken).unwrap_or_else(|e| e.into_inner());
                }
                if self.stop.load(Ordering::Acquire) {
                    break;
                }
            }

            let t0 = Instant::now();
            let flushed = unsafe { DwmFlush() } == 0;
            let elapsed_us = t0.elapsed().as_micros() as u64;
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            if !flushed || should_fallback_from_flush(elapsed_us) {
                wait_fallback(refresh_interval_us(self.refresh_hz.load(Ordering::Relaxed)));
            }
            if self.stop.load(Ordering::Acquire) {
                break;
            }

            let (mut frame_id, mut vblank_us, mut period_us) = (
                self.frame_id.load(Ordering::Relaxed).wrapping_add(1),
                now_us(),
                refresh_interval_us(self.refresh_hz.load(Ordering::Relaxed)),
            );
            let freq = qpc_freq();
            let mut info: DWM_TIMING_INFO = unsafe { zeroed() };
            info.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
            if freq > 0 && unsafe { DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut info) } >= 0 {
                if info.cRefresh > 0 {
                    frame_id = info.cRefresh;
                }
                if info.qpcVBlank > 0 {
                    vblank_us = qpc_to_us(info.qpcVBlank, freq);
                }
                if info.qpcRefreshPeriod > 0 {
                    period_us = qpc_to_us(info.qpcRefreshPeriod, freq).max(200);
                }
            }
            self.frame_id.store(frame_id, Ordering::Release);
            self.vblank_us.store(vblank_us, Ordering::Release);
            self.period_us.store(period_us, Ordering::Release);
            let frame_lp = (frame_id & 0x7FFF_FFFF) as isize;

            for (i, slot) in self.slots.iter().enumerate() {
                if !slot.active.load(Ordering::Acquire) {
                    continue;
                }
                let hwnd = slot.hwnd.load(Ordering::Acquire);
                if hwnd == 0 {
                    slot.active.store(false, Ordering::Release);
                    continue;
                }
                if slot.pending.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    let posted = unsafe { PostMessageW(hwnd as HWND, WM_APP_VSYNC, i, frame_lp) } != 0;
                    if !posted {
                        slot.active.store(false, Ordering::Release);
                        slot.pending.store(false, Ordering::Release);
                    }
                }
            }
        }

        if !timer.is_null() {
            unsafe { CloseHandle(timer) };
        }
    }
}

pub fn global() -> &'static Pacer {
    PACER.get_or_init(Pacer::new)
}

/// Returns the most recent DWM hardware composition frame snapshot.
pub fn current_frame() -> FrameSnapshot {
    let Some(p) = PACER.get() else {
        return FrameSnapshot::default();
    };
    FrameSnapshot {
        frame_id: p.frame_id.load(Ordering::Acquire),
        vblank_us: p.vblank_us.load(Ordering::Acquire),
        period_us: p.period_us.load(Ordering::Acquire),
    }
}

/// Queries the real active display frequency (Hz) of the monitor hosting `hwnd` with no upper cap.
///
/// # Safety
/// `hwnd` must be null or a valid window handle.
pub unsafe fn monitor_refresh_hz(hwnd: HWND) -> u32 {
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi: MONITORINFOEXW = unsafe { zeroed() };
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(mon, &mut mi as *mut _ as *mut _) } == 0 {
        return 60;
    }
    let mut dm: DEVMODEW = unsafe { zeroed() };
    dm.dmSize = size_of::<DEVMODEW>() as u16;
    if unsafe { EnumDisplaySettingsW(mi.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } == 0 {
        return 60;
    }
    if dm.dmDisplayFrequency <= 1 {
        60
    } else {
        dm.dmDisplayFrequency.max(30)
    }
}

/// Updates the cached fallback refresh rate from the monitor hosting `hwnd`.
///
/// # Safety
/// `hwnd` must be null or a valid window handle.
pub unsafe fn update_refresh_hz(hwnd: HWND) {
    let hz = unsafe { monitor_refresh_hz(hwnd) };
    global().refresh_hz.store(hz, Ordering::Relaxed);
}

/// Requests uncapped native-VSync ticks for `(hwnd, slot)` until `cancel(slot)` is called.
pub fn request(hwnd: HWND, slot: u8) {
    let idx = slot as usize;
    if hwnd.is_null() || idx >= SLOT_COUNT {
        return;
    }
    let p = global();
    let (changed, was_active) = p.record_request(hwnd, slot);
    if changed {
        // Keep the fallback timer aligned with the target display (RDP or DWM without composition).
        unsafe { update_refresh_hz(hwnd) };
    }
    p.ensure_thread();
    if !was_active {
        p.wake();
    }
}

/// Stops requesting VSync ticks for `slot`; when every slot is idle the pacer thread sleeps.
pub fn cancel(slot: u8) {
    let idx = slot as usize;
    if idx >= SLOT_COUNT {
        return;
    }
    let s = &global().slots[idx];
    s.active.store(false, Ordering::Release);
    s.pending.store(false, Ordering::Release);
    s.hwnd.store(0, Ordering::Release);
}

/// Clears the coalescing flag when the UI thread begins handling `WM_APP_VSYNC` for `slot`.
pub fn ack(slot: u8) {
    let idx = slot as usize;
    if idx >= SLOT_COUNT {
        return;
    }
    global().slots[idx].pending.store(false, Ordering::Release);
}

pub fn is_any_active() -> bool {
    PACER.get().is_some_and(Pacer::any_active)
}

/// Stops the background pacer thread cleanly during shutdown.
pub fn stop() {
    let Some(p) = PACER.get() else { return };
    p.stop.store(true, Ordering::Release);
    for s in &p.slots {
        s.active.store(false, Ordering::Release);
        s.pending.store(false, Ordering::Release);
    }
    p.wake();
    if let Ok(mut guard) = p.thread.lock() {
        if let Some(handle) = guard.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_decay_matches_across_60_144_180_240_540_hz() {
        let simulate = |hz: u32| {
            let dt = 1.0 / hz as f32;
            let steps = (0.1 * hz as f32).round() as usize;
            let mut val = 0.0f32;
            for _ in 0..steps {
                val += (1.0 - val) * exp_decay_factor(21.4, dt);
            }
            let exact = 1.0 - (-21.4 * (steps as f32 * dt)).exp();
            (val, exact)
        };
        for hz in [60, 144, 180, 240, 360, 540] {
            let (val, exact) = simulate(hz);
            assert!((val - exact).abs() < 0.0001, "hz={hz} val={val} exact={exact}");
        }
        let r60 = simulate(60).0;
        let r180 = simulate(180).0;
        let r240 = simulate(240).0;
        let r540 = simulate(540).0;
        assert!((r180 - r60).abs() < 0.0001);
        assert!((r240 - r60).abs() < 0.0001);
        assert!((r540 - r60).abs() < 0.0001);
    }

    #[test]
    fn refresh_interval_has_no_180_or_360_cap() {
        assert_eq!(refresh_interval_us(0), 33_333);
        assert_eq!(refresh_interval_us(60), 16_666);
        assert_eq!(refresh_interval_us(180), 5_555);
        assert_eq!(refresh_interval_us(240), 4_166);
        assert_eq!(refresh_interval_us(360), 2_777);
        assert_eq!(refresh_interval_us(540), 1_851);
        assert_eq!(refresh_interval_us(1000), 1_000);
        assert_eq!(refresh_interval_us(9999), 200);
    }

    #[test]
    fn flush_fallback_allows_ultra_high_hz() {
        assert!(should_fallback_from_flush(0));
        assert!(should_fallback_from_flush(199));
        assert!(!should_fallback_from_flush(200));
        assert!(!should_fallback_from_flush(1851));
        assert!(!should_fallback_from_flush(5555));
    }

    #[test]
    fn qpc_now_us_is_monotonic_and_nonzero() {
        let a = now_us();
        let b = now_us();
        assert!(a >= 1);
        assert!(b >= a);
    }

    #[test]
    fn frame_dt_secs_clamps_and_advances() {
        let mut last = 0u64;
        let first = compute_frame_dt(1_000_000, 1_000_000, 5_555, &mut last);
        assert!((first - 0.005_555).abs() < 1e-5);
        assert_eq!(last, 1_000_000);

        let second = compute_frame_dt(1_005_600, 1_005_555, 5_555, &mut last);
        assert!((second - 0.005_555).abs() < 1e-5);
        assert_eq!(last, 1_005_555);

        let clamped = compute_frame_dt(2_000_000, 2_000_000, 5_555, &mut last);
        assert_eq!(clamped, 0.05);
    }

    #[test]
    fn timing_period_conversion_has_no_fps_cap() {
        // 10 MHz QPC: 240 Hz = 41666 ticks, 540 Hz = 18518 ticks, 1000 Hz = 10000 ticks
        assert_eq!(qpc_to_us(41_666, 10_000_000), 4_166);
        assert_eq!(qpc_to_us(18_518, 10_000_000), 1_851);
        assert_eq!(qpc_to_us(10_000, 10_000_000), 1_000);
        assert_eq!(qpc_to_us(1_000_000_000_000, 10_000_000), 100_000_000_000);
        assert_eq!(qpc_to_us(100, 0), 0);
    }

    #[test]
    fn slot_count_supports_24_concurrent_slots() {
        assert_eq!(SLOT_COUNT, 24);
        assert!(global().slots.len() >= 24);
    }

    #[test]
    fn request_resets_pending_when_hwnd_changes_or_reactivates() {
        let p = Pacer::new();
        let s = &p.slots[0];
        // Active with hwnd=1 and stale pending=true -> switching to hwnd=2 clears pending.
        s.hwnd.store(1, Ordering::Release);
        s.active.store(true, Ordering::Release);
        s.pending.store(true, Ordering::Release);
        let (refresh, was_active) = p.record_request(2usize as HWND, 0);
        assert!(refresh && was_active);
        assert_eq!(s.hwnd.load(Ordering::Acquire), 2);
        assert!(!s.pending.load(Ordering::Acquire));

        // Same hwnd=2 while inactive with stale pending=true -> reactivation clears pending.
        s.active.store(false, Ordering::Release);
        s.pending.store(true, Ordering::Release);
        let (refresh, was_active) = p.record_request(2usize as HWND, 0);
        assert!(refresh && !was_active);
        assert!(s.active.load(Ordering::Acquire));
        assert!(!s.pending.load(Ordering::Acquire));
    }
}
