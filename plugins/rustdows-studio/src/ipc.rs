//! Win32 IPC host controller for standalone `Rustdows Studio`.
//! Coordinates single-instance focus, `Win+Shift+R` stop, `Ctrl+Shift+M` mic mute,
//! and `WM_COPYDATA` recording-saved toast delivery to `topbar.exe` (when running).

use super::{Film, plan::Rt, region, studio};
use std::{
    mem::zeroed,
    ptr::{null, null_mut},
    sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
    },
    UI::WindowsAndMessaging::*,
};

pub(crate) const REC_DONE_COPYDATA: usize = 0x5244_5243;
const WIRE_MAGIC: &[u8; 4] = b"RDRC";
const MAX_WIRE_BYTES: usize = 65_536;
const HOST_CLASS: &str = "RustdowsRecHost";
const HOST_IDLE_MSG: u32 = WM_APP + 77;

static HOST_HW: AtomicIsize = AtomicIsize::new(0);
static MSG_STATE: AtomicU32 = AtomicU32::new(0);
static MSG_OPEN_STUDIO: AtomicU32 = AtomicU32::new(0);
static MSG_STOP: AtomicU32 = AtomicU32::new(0);
static MSG_MIC_MUTE: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct CopyData {
    dw: usize,
    cb: u32,
    p: *const u8,
}

pub(crate) enum HostStart {
    Studio,
    Region(Rt, bool),
}

fn reg_msg(slot: &AtomicU32, name: &str) -> u32 {
    let cur = slot.load(Relaxed);
    if cur != 0 {
        return cur;
    }
    let m = unsafe { RegisterWindowMessageW(crate::wide(name).as_ptr()) };
    if m != 0 {
        slot.store(m, Relaxed);
    }
    m
}

pub(crate) fn state_msg() -> u32 {
    reg_msg(&MSG_STATE, "RustdowsRecState")
}

fn open_studio_msg() -> u32 {
    reg_msg(&MSG_OPEN_STUDIO, "RustdowsOpenStudio")
}

fn stop_msg() -> u32 {
    reg_msg(&MSG_STOP, "RustdowsRecStop")
}

fn mic_mute_msg() -> u32 {
    reg_msg(&MSG_MIC_MUTE, "RustdowsRecMicMute")
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

pub(crate) fn encode_done(res: &Result<Film, String>) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(WIRE_MAGIC);
    match res {
        Ok((path, None)) => {
            out.push(0);
            push_str(&mut out, path);
        }
        Ok((path, Some(why))) => {
            out.push(1);
            push_str(&mut out, path);
            push_str(&mut out, why);
        }
        Err(err) => {
            out.push(2);
            push_str(&mut out, err);
        }
    }
    out
}

pub(crate) fn parse_region_args(args: &[String]) -> Option<(Rt, bool)> {
    let idx = args.iter().position(|a| a == "--region" || a == "--recorder-region")?;
    let l: i32 = args.get(idx + 1)?.parse().ok()?;
    let t: i32 = args.get(idx + 2)?.parse().ok()?;
    let r: i32 = args.get(idx + 3)?.parse().ok()?;
    let b: i32 = args.get(idx + 4)?.parse().ok()?;
    if r <= l || b <= t {
        return None;
    }
    let sound = match args.get(idx + 5)?.as_str() {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    Some(((l, t, r, b), sound))
}

unsafe fn allow_fg_for_window(hw: HWND) {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hw, &mut pid);
    if pid != 0 {
        AllowSetForegroundWindow(pid);
    }
}

pub(crate) unsafe fn notify_bar_state(running: bool) {
    let bar = FindWindowW(crate::wide("topbar").as_ptr(), crate::wide("topbar").as_ptr());
    let sm = state_msg();
    if !bar.is_null() && sm != 0 {
        PostMessageW(bar, sm, usize::from(running), 0);
    }
}

pub(crate) unsafe fn notify_bar_done(res: &Result<Film, String>) {
    let bar = FindWindowW(crate::wide("topbar").as_ptr(), crate::wide("topbar").as_ptr());
    if bar.is_null() {
        return;
    }
    let wire = encode_done(res);
    if wire.is_empty() || wire.len() > MAX_WIRE_BYTES {
        return;
    }
    let cds = CopyData { dw: REC_DONE_COPYDATA, cb: wire.len() as u32, p: wire.as_ptr() };
    let mut out = 0usize;
    let from = HOST_HW.load(Relaxed) as WPARAM;
    SendMessageTimeoutW(bar, WM_COPYDATA, from, &cds as *const _ as LPARAM, SMTO_ABORTIFHUNG, 3000, &mut out);
}

pub(crate) fn notify_host_idle() {
    let hw = HOST_HW.load(Relaxed) as HWND;
    if !hw.is_null() {
        unsafe { PostMessageW(hw, HOST_IDLE_MSG, 0, 0) };
    }
}

unsafe extern "system" fn host_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != 0 && msg == open_studio_msg() {
        studio::open_studio_local();
        return 0;
    }
    if msg != 0 && msg == stop_msg() {
        super::stop_local();
        return 0;
    }
    if msg != 0 && msg == mic_mute_msg() {
        super::toggle_mic_mute_local();
        return 0;
    }
    if msg == HOST_IDLE_MSG {
        if !studio::is_open_local() && !super::running_local() && !region::is_active() {
            DestroyWindow(hw);
        }
        return 0;
    }
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hw, msg, wp, lp)
}

pub(crate) unsafe fn run_host(initial: HostStart) {
    let init_mutex = CreateMutexW(null(), 0, crate::wide("Local\\RustdowsRecHostInit").as_ptr());
    if !init_mutex.is_null() {
        WaitForSingleObject(init_mutex, 2000);
    }
    if matches!(initial, HostStart::Studio) {
        let existing_studio = FindWindowW(crate::wide("RustdowsRecStudio").as_ptr(), null());
        if !existing_studio.is_null() {
            allow_fg_for_window(existing_studio);
            if IsIconic(existing_studio) != 0 {
                ShowWindow(existing_studio, SW_RESTORE);
            }
            PostMessageW(existing_studio, rustdows_common::fg::WM_FORCE, 0, 0);
            if !init_mutex.is_null() {
                ReleaseMutex(init_mutex);
                CloseHandle(init_mutex);
            }
            return;
        }
        let existing_host = FindWindowW(crate::wide(HOST_CLASS).as_ptr(), null());
        if !existing_host.is_null() {
            allow_fg_for_window(existing_host);
            let m = open_studio_msg();
            if m != 0 {
                PostMessageW(existing_host, m, 0, 0);
            }
            if !init_mutex.is_null() {
                ReleaseMutex(init_mutex);
                CloseHandle(init_mutex);
            }
            return;
        }
    }

    let hi = GetModuleHandleW(null());
    let cls = crate::wide(HOST_CLASS);
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = hi;
    wc.lpfnWndProc = Some(host_proc);
    wc.lpszClassName = cls.as_ptr();
    RegisterClassW(&wc);
    let hw = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        cls.as_ptr(),
        null(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        null_mut(),
        null_mut(),
        hi,
        null(),
    );
    if !init_mutex.is_null() {
        ReleaseMutex(init_mutex);
        CloseHandle(init_mutex);
    }
    if hw.is_null() {
        return;
    }

    HOST_HW.store(hw as isize, Relaxed);
    for m in [open_studio_msg(), stop_msg(), mic_mute_msg()] {
        if m != 0 {
            ChangeWindowMessageFilterEx(hw, m, MSGFLT_ALLOW, null_mut());
        }
    }

    match initial {
        HostStart::Studio => studio::open_studio_local(),
        HostStart::Region(r, sound) => super::start_local(r, sound),
    }

    let mut msg: MSG = zeroed();
    while rustdows_common::msg::next(&mut msg) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    HOST_HW.store(0, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_args_accept_short_and_legacy_flags() {
        let s = |a: &[&str]| a.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_region_args(&s(&["rustdows-studio.exe", "--region", "0", "0", "1920", "1080", "1"])),
            Some(((0, 0, 1920, 1080), true))
        );
        assert_eq!(
            parse_region_args(&s(&["rustdows-studio.exe", "--recorder-region", "-1920", "0", "0", "1080", "0"])),
            Some(((-1920, 0, 0, 1080), false))
        );
        assert_eq!(parse_region_args(&s(&["rustdows-studio.exe", "--studio"])), None);
    }
}
