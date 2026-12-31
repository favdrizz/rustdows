//! Shut down, restart, sleep, sign out. Used by the topbar (sleep) and the desktop's Alt+F4 box (rust-explorer).
use std::{
    io,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU8, Ordering::Relaxed},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES},
    System::{
        Power::{GetPwrCapabilities, GetSystemPowerStatus, SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS, SetSuspendState},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    ShutDown,
    Restart,
    Sleep,
    SignOut,
}

impl Action {
    /// What `shutdown.exe` is given; None: not its job (sleep).
    pub fn shutdown_args(self) -> Option<&'static [&'static str]> {
        self.shutdown_args_for(self == Action::ShutDown && fast_startup())
    }

    fn shutdown_args_for(self, hybrid: bool) -> Option<&'static [&'static str]> {
        match self {
            Action::ShutDown if hybrid => Some(&["/s", "/hybrid", "/t", "0"]),
            Action::ShutDown => Some(&["/s", "/t", "0"]),
            Action::Restart => Some(&["/r", "/t", "0"]),
            Action::SignOut => Some(&["/l"]),
            Action::Sleep => None,
        }
    }

    /// Does it. Sleep returns only after wake-up: call from a thread that may block.
    pub fn run(self) -> io::Result<()> {
        match self.shutdown_args() {
            Some(args) => Command::new("shutdown.exe").args(args).creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(drop),
            None => {
                sleep_now();
                Ok(())
            }
        }
    }
}

/// Hibernation is switched on (`powercfg /h on`) and the PC can do it. Windows' own menus leave Hibernate out otherwise:
/// `shutdown /h` then fails without a word, and the menu item looked dead (#458).
pub fn can_hibernate() -> bool {
    let mut c: SYSTEM_POWER_CAPABILITIES = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetPwrCapabilities(&mut c) };
    ok && c.SystemS4 && c.HiberFilePresent
}

/// Live hardware power & battery snapshot distinguishing Desktop PCs, Desktop UPS units, and Laptops.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BatteryStatus {
    /// `true` when a physical battery is installed and reported by Windows (`BatteryFlag` lacks `128` NoSystemBattery).
    pub has_battery: bool,
    /// `true` when the machine is a laptop/portable (`LidPresent` or non-short-term system battery).
    pub is_laptop: bool,
    /// Charge level `0..=100` (`None` when no battery is installed).
    pub percent: Option<u8>,
    /// `true` on AC wall power (always `true` on desktops without a battery).
    pub ac_online: bool,
    /// `true` while actively charging (`BatteryFlag & 8 != 0`).
    pub charging: bool,
    /// `true` when Windows Battery Saver / Energy Saver is active (`SystemStatusFlag == 1`).
    pub battery_saver: bool,
    /// Estimated remaining discharge runtime in seconds (`None` on AC or while Windows is still estimating).
    pub remaining_secs: Option<u32>,
}

impl Default for BatteryStatus {
    fn default() -> Self {
        Self {
            has_battery: false,
            is_laptop: false,
            percent: None,
            ac_online: true,
            charging: false,
            battery_saver: false,
            remaining_secs: None,
        }
    }
}

impl BatteryStatus {
    /// `true` when running unplugged on battery power.
    pub fn on_battery(self) -> bool {
        self.has_battery && !self.ac_online
    }

    /// `true` when discharging on battery at or below `20%`.
    pub fn is_low(self) -> bool {
        self.on_battery() && self.percent.is_some_and(|p| p <= 20)
    }

    /// `true` when discharging on battery at or below `5%` (imminent hibernate/shutdown threshold).
    pub fn is_critical(self) -> bool {
        self.on_battery() && self.percent.is_some_and(|p| p <= 5)
    }

    /// Formats `remaining_secs` into `(hours, minutes)` when valid (`1 min ..= 24 h`).
    pub fn remaining_hm(self) -> Option<(u32, u32)> {
        let secs = self.remaining_secs?;
        if !(60..=86_400).contains(&secs) {
            return None;
        }
        let mins = (secs + 30) / 60;
        Some((mins / 60, mins % 60))
    }

    /// Pure hardware decoder used by `battery_status()` and unit tests across all PC / laptop topologies.
    pub fn from_raw(
        sps_ok: bool,
        sps: &SYSTEM_POWER_STATUS,
        caps_ok: bool,
        caps: &SYSTEM_POWER_CAPABILITIES,
        last_known_pct: Option<u8>,
    ) -> Self {
        if !sps_ok {
            return Self {
                is_laptop: caps_ok && caps.LidPresent,
                ..Self::default()
            };
        }
        let flag_known = sps.BatteryFlag != 255;
        let no_battery_flag = (sps.BatteryFlag & 128) != 0;
        let has_battery = if flag_known {
            !no_battery_flag
        } else {
            caps_ok && caps.SystemBatteriesPresent && sps.BatteryLifePercent <= 100
        };
        let ups_only = caps_ok && caps.BatteriesAreShortTerm && !caps.LidPresent;
        let is_laptop = (caps_ok && caps.LidPresent) || (has_battery && !ups_only);
        if !has_battery {
            return Self {
                has_battery: false,
                is_laptop,
                percent: None,
                ac_online: true,
                charging: false,
                battery_saver: false,
                remaining_secs: None,
            };
        }
        let percent = if sps.BatteryLifePercent <= 100 {
            Some(sps.BatteryLifePercent)
        } else {
            // Brief 255 reading right after sleep wake-up: hold previous valid charge or 100% on AC so UI never flickers.
            last_known_pct.or(if sps.ACLineStatus == 1 { Some(100) } else { Some(50) })
        };
        let ac_online = sps.ACLineStatus == 1;
        let charging = flag_known && (sps.BatteryFlag & 8) != 0;
        let battery_saver = sps.SystemStatusFlag == 1;
        let remaining_secs = (!ac_online && sps.BatteryLifeTime != u32::MAX && sps.BatteryLifeTime >= 60)
            .then_some(sps.BatteryLifeTime);
        Self {
            has_battery: true,
            is_laptop,
            percent,
            ac_online,
            charging,
            battery_saver,
            remaining_secs,
        }
    }
}

/// Queries live Windows battery & laptop chassis state (`0` allocations, safe to poll from UI or capture threads).
pub fn battery_status() -> BatteryStatus {
    static LAST_PCT: AtomicU8 = AtomicU8::new(255);
    let mut sps: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let mut caps: SYSTEM_POWER_CAPABILITIES = unsafe { std::mem::zeroed() };
    let sps_ok = unsafe { GetSystemPowerStatus(&mut sps) } != 0;
    let caps_ok = unsafe { GetPwrCapabilities(&mut caps) };
    let prev = match LAST_PCT.load(Relaxed) {
        p @ 0..=100 => Some(p),
        _ => None,
    };
    let st = BatteryStatus::from_raw(sps_ok, &sps, caps_ok, &caps, prev);
    if !st.has_battery {
        LAST_PCT.store(255, Relaxed);
    } else if sps_ok && sps.BatteryLifePercent <= 100 {
        LAST_PCT.store(sps.BatteryLifePercent, Relaxed);
    }
    st
}

/// Fast Startup (hybrid shut down) is on in Windows: `HiberbootEnabled` is 1 and hibernation is available.
/// Windows' own Shut down keeps the kernel session then, and so does ours (#1038).
pub fn fast_startup() -> bool {
    can_hibernate() && crate::reg::get_dword(r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Power", "HiberbootEnabled") == Some(1)
}

/// Sleep (S3 / modern standby), never hibernate. SetSuspendState needs the shutdown privilege switched on in our token.
/// Not `rundll32 powrprof.dll,SetSuspendState`: rundll32 passes garbage arguments and the PC hibernates instead.
/// On a Modern Standby (S0 low power idle) PC SetSuspendState() itself hibernates when hibernation is on (Windows 8+
/// behaviour), so there the display is turned off instead: the system then enters Modern Standby, as Windows' Sleep does.
pub fn sleep_now() {
    use windows_sys::Win32::{
        System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES},
        UI::WindowsAndMessaging::{HWND_BROADCAST, PostMessageW, SC_MONITORPOWER, WM_SYSCOMMAND},
    };
    let mut caps: SYSTEM_POWER_CAPABILITIES = unsafe { std::mem::zeroed() };
    if unsafe { GetPwrCapabilities(&mut caps) } && caps.AoAc {
        unsafe { PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2) };
        return;
    }
    unsafe {
        let mut tok = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut tok) != 0 {
            let mut tp: TOKEN_PRIVILEGES = std::mem::zeroed();
            tp.PrivilegeCount = 1;
            tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            let name: Vec<u16> = "SeShutdownPrivilege".encode_utf16().chain([0]).collect();
            if LookupPrivilegeValueW(null(), name.as_ptr(), &mut tp.Privileges[0].Luid) != 0 {
                AdjustTokenPrivileges(tok, 0, &tp, 0, null_mut(), null_mut());
            }
            CloseHandle(tok);
        }
        SetSuspendState(false, false, false);
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, BatteryStatus, SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS};

    #[test]
    fn each_action_asks_for_the_right_thing() {
        assert_eq!(Action::ShutDown.shutdown_args_for(false), Some(&["/s", "/t", "0"][..]));
        assert_eq!(Action::ShutDown.shutdown_args_for(true), Some(&["/s", "/hybrid", "/t", "0"][..]));
        assert_eq!(Action::Restart.shutdown_args_for(true), Some(&["/r", "/t", "0"][..]));
        assert_eq!(Action::Restart.shutdown_args_for(false), Some(&["/r", "/t", "0"][..]));
        assert_eq!(Action::SignOut.shutdown_args_for(false), Some(&["/l"][..]));
        assert_eq!(Action::Sleep.shutdown_args_for(false), None);
    }

    #[test]
    fn battery_status_distinguishes_desktop_laptop_ups_and_wake_glitches() {
        // 1) Desktop PC: BatteryFlag = 128 (NoSystemBattery), no lid, AC = 1
        let mut sps: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        let mut caps: SYSTEM_POWER_CAPABILITIES = unsafe { std::mem::zeroed() };
        sps.ACLineStatus = 1;
        sps.BatteryFlag = 128;
        sps.BatteryLifePercent = 255;
        sps.BatteryLifeTime = u32::MAX;
        let desk = BatteryStatus::from_raw(true, &sps, true, &caps, None);
        assert!(!desk.has_battery && !desk.is_laptop && desk.ac_online && desk.percent.is_none());
        assert!(!desk.on_battery() && !desk.is_low() && !desk.is_critical());

        // 2) Laptop on battery at 74% with 2h 15m left
        caps.LidPresent = true;
        caps.SystemBatteriesPresent = true;
        sps.ACLineStatus = 0;
        sps.BatteryFlag = 1;
        sps.BatteryLifePercent = 74;
        sps.BatteryLifeTime = 2 * 3600 + 15 * 60;
        let lap = BatteryStatus::from_raw(true, &sps, true, &caps, None);
        assert!(lap.has_battery && lap.is_laptop && lap.on_battery());
        assert_eq!(lap.percent, Some(74));
        assert_eq!(lap.remaining_hm(), Some((2, 15)));
        assert!(!lap.is_low() && !lap.is_critical());

        // 3) Laptop plugged in & charging at 62%
        sps.ACLineStatus = 1;
        sps.BatteryFlag = 8;
        sps.BatteryLifePercent = 62;
        let chg = BatteryStatus::from_raw(true, &sps, true, &caps, Some(61));
        assert!(chg.has_battery && chg.is_laptop && chg.ac_online && chg.charging);
        assert!(!chg.on_battery());
        assert_eq!(chg.remaining_hm(), None);

        // 4) Laptop waking from sleep with momentary 255 percent keeps last known charge (no dock jump!)
        sps.BatteryLifePercent = 255;
        let wake = BatteryStatus::from_raw(true, &sps, true, &caps, Some(62));
        assert!(wake.has_battery && wake.percent == Some(62));

        // 5) Low (18%) and Critical (5%) on battery
        sps.ACLineStatus = 0;
        sps.BatteryFlag = 2;
        sps.BatteryLifePercent = 18;
        let low = BatteryStatus::from_raw(true, &sps, true, &caps, None);
        assert!(low.is_low() && !low.is_critical());
        sps.BatteryLifePercent = 5;
        let crit = BatteryStatus::from_raw(true, &sps, true, &caps, None);
        assert!(crit.is_low() && crit.is_critical());

        // 6) Laptop on AC with removable battery pulled out: LidPresent = true, has_battery = false
        sps.ACLineStatus = 1;
        sps.BatteryFlag = 128;
        let pulled = BatteryStatus::from_raw(true, &sps, true, &caps, None);
        assert!(!pulled.has_battery && pulled.is_laptop && pulled.ac_online);

        // 7) Desktop PC with external UPS (BatteriesAreShortTerm = true, LidPresent = false)
        caps.LidPresent = false;
        caps.BatteriesAreShortTerm = true;
        sps.BatteryFlag = 1;
        sps.BatteryLifePercent = 100;
        let ups = BatteryStatus::from_raw(true, &sps, true, &caps, None);
        assert!(ups.has_battery && !ups.is_laptop);
    }
}
