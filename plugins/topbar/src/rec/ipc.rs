//! Out-of-process recorder isolation (`topbar.exe --recorder-host` / `--recorder-region`)
//! and lightweight Win32 IPC (`RegisterWindowMessageW` + `WM_COPYDATA`) with `topbar.exe`.

use super::{Film, plan::Rt, studio};
use std::{
    mem::zeroed,
    os::windows::process::CommandExt,
    process::Command,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering::Relaxed},
    thread,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
    },
    UI::WindowsAndMessaging::*,
};

/// Unique `COPYDATASTRUCT::dwData` magic (`"RDRC"`) for finished-recording delivery to `topbar.exe`.
pub(crate) const REC_DONE_COPYDATA: usize = 0x5244_5243;
const WIRE_MAGIC: &[u8; 4] = b"RDRC";
const MAX_WIRE_BYTES: usize = 65_536;
const HOST_CLASS: &str = "RustdowsRecHost";
const HOST_IDLE_MSG: u32 = WM_APP + 77;
const NO_WINDOW: u32 = 0x0800_0000;

static IN_HOST: AtomicBool = AtomicBool::new(false);
static HOST_HW: AtomicIsize = AtomicIsize::new(0);
static CLIP_ACTIVE: AtomicBool = AtomicBool::new(false);
static REMOTE_RUNNING: AtomicBool = AtomicBool::new(false);
static HOST_CHILDREN: AtomicUsize = AtomicUsize::new(0);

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

pub(crate) fn is_host_process() -> bool {
    IN_HOST.load(Relaxed)
}

pub(crate) fn remote_running() -> bool {
    REMOTE_RUNNING.load(Relaxed)
}

pub(crate) fn set_remote_running(on: bool) {
    REMOTE_RUNNING.store(on, Relaxed);
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn take_str<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let len_end = pos.checked_add(4)?;
    let len_bytes: [u8; 4] = buf.get(*pos..len_end)?.try_into().ok()?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    let end = len_end.checked_add(len)?;
    let s = std::str::from_utf8(buf.get(len_end..end)?).ok()?;
    *pos = end;
    Some(s)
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

pub(crate) fn decode_done(bytes: &[u8]) -> Option<Result<Film, String>> {
    if bytes.len() < 5 || bytes.len() > MAX_WIRE_BYTES || &bytes[..4] != WIRE_MAGIC {
        return None;
    }
    let tag = bytes[4];
    let mut pos = 5;
    let res = match tag {
        0 => {
            let path = take_str(bytes, &mut pos)?.to_string();
            Ok((path, None))
        }
        1 => {
            let path = take_str(bytes, &mut pos)?.to_string();
            let why = take_str(bytes, &mut pos)?.to_string();
            Ok((path, Some(why)))
        }
        2 => {
            let err = take_str(bytes, &mut pos)?.to_string();
            Err(err)
        }
        _ => return None,
    };
    (pos == bytes.len()).then_some(res)
}

pub(crate) fn parse_region_args(args: &[String]) -> Option<(Rt, bool)> {
    let idx = args.iter().position(|a| a == "--recorder-region")?;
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

unsafe fn spawn_host_process(args: &[String]) {
    let Ok(exe) = std::env::current_exe() else { return };
    let Ok(mut child) = Command::new(exe).args(args).creation_flags(NO_WINDOW).spawn() else { return };
    HOST_CHILDREN.fetch_add(1, Relaxed);
    thread::spawn(move || {
        let _ = child.wait();
        if HOST_CHILDREN.fetch_sub(1, Relaxed) == 1 {
            REMOTE_RUNNING.store(false, Relaxed);
            let bar = crate::BAR.load(Relaxed) as HWND;
            let sm = state_msg();
            if !bar.is_null() && sm != 0 {
                PostMessageW(bar, sm, 0, 0);
            }
        }
    });
}

/// Called from `topbar.exe` to focus an existing Studio/host or spawn an isolated `--recorder-host`.
pub(crate) unsafe fn spawn_or_focus_studio() {
    let existing_studio = FindWindowW(crate::wide("RustdowsRecStudio").as_ptr(), null());
    if !existing_studio.is_null() {
        allow_fg_for_window(existing_studio);
        PostMessageW(existing_studio, rustdows_common::fg::WM_FORCE, 0, 0);
        return;
    }
    let existing_host = FindWindowW(crate::wide(HOST_CLASS).as_ptr(), null());
    if !existing_host.is_null() {
        allow_fg_for_window(existing_host);
        let m = open_studio_msg();
        if m != 0 {
            PostMessageW(existing_host, m, 0, 0);
            return;
        }
    }
    spawn_host_process(&["--recorder-host".to_string()]);
}

/// Called from `topbar.exe` (via `clip.rs`) to launch a region recording in an isolated child process.
pub(crate) unsafe fn spawn_region(r: Rt, sound: bool) {
    let args = vec![
        "--recorder-region".to_string(),
        r.0.to_string(),
        r.1.to_string(),
        r.2.to_string(),
        r.3.to_string(),
        if sound { "1" } else { "0" }.to_string(),
    ];
    spawn_host_process(&args);
}

unsafe fn broadcast_to_hosts(msg: u32) {
    if msg == 0 {
        return;
    }
    let cls = crate::wide(HOST_CLASS);
    let mut prev = null_mut();
    loop {
        let hw = FindWindowExW(null_mut(), prev, cls.as_ptr(), null());
        if hw.is_null() {
            break;
        }
        PostMessageW(hw, msg, 0, 0);
        prev = hw;
    }
}

pub(crate) unsafe fn send_stop_to_host() {
    broadcast_to_hosts(stop_msg());
}

pub(crate) unsafe fn send_mic_mute_to_host() {
    broadcast_to_hosts(mic_mute_msg());
}

/// Called inside `--recorder-host` to notify `topbar.exe` whether recording is active.
pub(crate) unsafe fn notify_bar_state(running: bool) {
    let bar = FindWindowW(crate::wide("topbar").as_ptr(), crate::wide("topbar").as_ptr());
    let sm = state_msg();
    if !bar.is_null() && sm != 0 {
        PostMessageW(bar, sm, usize::from(running), 0);
    }
}

/// Called inside `--recorder-host` to deliver the completed `Film` (or error) to `topbar.exe` for `rec_notice`.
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

/// Called in `topbar.exe`'s `wndproc` on `WM_COPYDATA`. Returns `true` if the payload was a valid recorder notice.
pub(crate) unsafe fn handle_bar_copydata(lp: LPARAM) -> bool {
    if lp == 0 {
        return false;
    }
    let cds = &*(lp as *const CopyData);
    if cds.dw != REC_DONE_COPYDATA || cds.p.is_null() || cds.cb == 0 || (cds.cb as usize) > MAX_WIRE_BYTES {
        return false;
    }
    let bytes = std::slice::from_raw_parts(cds.p, cds.cb as usize);
    let Some(res) = decode_done(bytes) else { return false };
    if let Ok(mut d) = super::DONE.lock() {
        *d = Some(res);
        true
    } else {
        false
    }
}

pub(crate) fn notify_host_idle() {
    let hw = HOST_HW.load(Relaxed) as HWND;
    if !hw.is_null() {
        unsafe { PostMessageW(hw, HOST_IDLE_MSG, 0, 0) };
    }
}

/// Arms `CLIP_ACTIVE` synchronously before closing Studio so the host process never exits while the user draws a region.
pub(crate) fn start_region_from_studio() {
    if is_host_process() {
        if CLIP_ACTIVE.swap(true, Relaxed) {
            return;
        }
        thread::spawn(|| {
            unsafe { crate::clip::run(true) };
            CLIP_ACTIVE.store(false, Relaxed);
            notify_host_idle();
        });
    } else {
        crate::clip::start(true);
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
        if !studio::is_open_local() && !super::running_local() && !CLIP_ACTIVE.load(Relaxed) {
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

/// Entry point of the isolated recorder process (`--recorder-host` / `--recorder-region`).
pub(crate) unsafe fn run_host(initial: HostStart) {
    let init_mutex = CreateMutexW(null(), 0, crate::wide("Local\\RustdowsRecHostInit").as_ptr());
    if !init_mutex.is_null() {
        WaitForSingleObject(init_mutex, 2000);
    }
    if matches!(initial, HostStart::Studio) {
        let existing_studio = FindWindowW(crate::wide("RustdowsRecStudio").as_ptr(), null());
        if !existing_studio.is_null() {
            allow_fg_for_window(existing_studio);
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

    IN_HOST.store(true, Relaxed);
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
    IN_HOST.store(false, Relaxed);
    crate::vsync::stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_data_abi_matches_win32_copydatastruct() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<CopyData>(), 24);
            assert_eq!(std::mem::offset_of!(CopyData, cb), 8);
            assert_eq!(std::mem::offset_of!(CopyData, p), 16);
        }
    }

    #[test]
    fn done_payload_roundtrips_ok_partial_err_and_turkish_paths() {
        let cases: Vec<Result<Film, String>> = vec![
            Ok((r"C:\Users\favdr\Videos\Kayıtlar\Örnek ğşİçöü 120FPS.mp4".into(), None)),
            Ok((r"C:\Temp\clip (2).mp4".into(), Some("Pencere kapatıldı: 0x80070005".into()))),
            Err("Bu Windows'ta Media Foundation bulunamadı".into()),
            Ok((String::new(), Some(String::new()))),
        ];
        for case in &cases {
            let wire = encode_done(case);
            assert!(!wire.is_empty());
            assert_eq!(decode_done(&wire).as_ref(), Some(case));
        }
    }

    #[test]
    fn done_payload_rejects_empty_truncated_and_unknown_tags() {
        assert_eq!(decode_done(&[]), None);
        assert_eq!(decode_done(b"RDR"), None);
        assert_eq!(decode_done(b"XXXX\x00\x00\x00\x00\x00"), None);
        assert_eq!(decode_done(b"RDRC\x09\x00\x00\x00\x00"), None);
        // Declared length 100 but only 2 bytes present.
        assert_eq!(decode_done(&[b'R', b'D', b'R', b'C', 0, 100, 0, 0, 0, b'a', b'b']), None);
        // Trailing garbage byte after a valid tag=0 empty path.
        assert_eq!(decode_done(&[b'R', b'D', b'R', b'C', 0, 0, 0, 0, 0, 0xFF]), None);
    }

    #[test]
    fn region_args_parse_valid_and_reject_malformed() {
        let s = |a: &[&str]| a.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_region_args(&s(&["topbar.exe", "--recorder-region", "10", "20", "1920", "1080", "1"])),
            Some(((10, 20, 1920, 1080), true))
        );
        // Negative secondary-monitor coordinates and silent flag.
        assert_eq!(
            parse_region_args(&s(&["topbar.exe", "--recorder-region", "-1920", "-100", "-100", "900", "0"])),
            Some(((-1920, -100, -100, 900), false))
        );
        // Reject inverted rect, bad sound flag, missing args.
        assert_eq!(parse_region_args(&s(&["topbar.exe", "--recorder-region", "500", "20", "100", "200", "1"])), None);
        assert_eq!(parse_region_args(&s(&["topbar.exe", "--recorder-region", "0", "0", "100", "100", "2"])), None);
        assert_eq!(parse_region_args(&s(&["topbar.exe", "--recorder-region", "0", "0", "100"])), None);
        assert_eq!(parse_region_args(&s(&["topbar.exe", "--recorder-host"])), None);
    }

    #[test]
    fn live_wm_copydata_delivers_film_into_done() {
        let expected: Result<Film, String> = Ok((r"C:\Users\favdr\Videos\Kayıt 120FPS.mp4".into(), None));
        let wire = encode_done(&expected);
        let cds = CopyData { dw: REC_DONE_COPYDATA, cb: wire.len() as u32, p: wire.as_ptr() };
        let ok = unsafe { handle_bar_copydata(&cds as *const CopyData as LPARAM) };
        assert!(ok);
        let got = super::super::DONE.lock().unwrap().take();
        assert_eq!(got, Some(expected));

        // Wrong dwData magic must be rejected without touching DONE.
        let bad = CopyData { dw: 0x1234, cb: wire.len() as u32, p: wire.as_ptr() };
        assert!(!unsafe { handle_bar_copydata(&bad as *const CopyData as LPARAM) });
        assert!(super::super::DONE.lock().unwrap().take().is_none());
    }
}
