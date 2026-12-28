//! IPC client bridging `topbar.exe` with standalone `rustdows-studio.exe`
//! (`RegisterWindowMessageW` + `WM_COPYDATA` + lock-free `REMOTE_RUNNING` watchdog).

use super::{Film, plan::Rt};
use std::{
    path::PathBuf,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    thread,
    time::Duration,
};
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

/// Unique `COPYDATASTRUCT::dwData` magic (`"RDRC"`) for finished-recording delivery to `topbar.exe`.
pub(crate) const REC_DONE_COPYDATA: usize = 0x5244_5243;
const WIRE_MAGIC: &[u8; 4] = b"RDRC";
const MAX_WIRE_BYTES: usize = 65_536;
const HOST_CLASS: &str = "RustdowsRecHost";

static REMOTE_RUNNING: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);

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

pub(crate) fn remote_running() -> bool {
    REMOTE_RUNNING.load(Relaxed)
}

/// Updates lock-free `REMOTE_RUNNING`. When turned `true`, starts a lightweight watchdog thread
/// that automatically clears the flag if `rustdows-studio.exe` exits unexpectedly (e.g. `taskkill /F`).
pub(crate) fn set_remote_running(on: bool) {
    REMOTE_RUNNING.store(on, Relaxed);
    if on && !WATCHING.swap(true, Relaxed) {
        thread::spawn(|| {
            loop {
                thread::sleep(Duration::from_millis(500));
                if !REMOTE_RUNNING.load(Relaxed) {
                    break;
                }
                let host = unsafe { FindWindowW(crate::wide(HOST_CLASS).as_ptr(), null()) };
                if host.is_null() {
                    REMOTE_RUNNING.store(false, Relaxed);
                    let bar = crate::BAR.load(Relaxed) as HWND;
                    let sm = state_msg();
                    if !bar.is_null() && sm != 0 {
                        unsafe { PostMessageW(bar, sm, 0, 0) };
                    }
                    break;
                }
            }
            WATCHING.store(false, Relaxed);
        });
    }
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

#[cfg(test)]
fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

#[cfg(test)]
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

/// Locates standalone `rustdows-studio.exe` beside `topbar.exe`, in `%ProgramFiles%\rustdows-studio`,
/// or in `%ProgramFiles%\topbar`.
pub(crate) fn find_studio_exe() -> Option<PathBuf> {
    let pf = PathBuf::from(rustdows_common::launch::program_files_dir());
    std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name("rustdows-studio.exe"))
        .filter(|p| p.is_file())
        .or_else(|| {
            let p = pf.join(r"rustdows-studio\rustdows-studio.exe");
            p.is_file().then_some(p)
        })
        .or_else(|| {
            let p = pf.join(r"topbar\rustdows-studio.exe");
            p.is_file().then_some(p)
        })
}

unsafe fn allow_fg_for_window(hw: HWND) {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hw, &mut pid);
    if pid != 0 {
        AllowSetForegroundWindow(pid);
    }
}

/// Restores/focuses an open `Rustdows Studio` window (even if minimized), notifies an active host,
/// or launches standalone `rustdows-studio.exe` unelevated as the signed-in user.
pub(crate) unsafe fn spawn_or_focus_studio() {
    let existing_studio = FindWindowW(crate::wide("RustdowsRecStudio").as_ptr(), null());
    if !existing_studio.is_null() {
        allow_fg_for_window(existing_studio);
        if IsIconic(existing_studio) != 0 {
            ShowWindow(existing_studio, SW_RESTORE);
        }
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
    if let Some(exe) = find_studio_exe() {
        let _ = rustdows_common::launch::executable_args(&exe, &[]);
    }
}

/// Launches a region recording in standalone `rustdows-studio.exe --region <l> <t> <r> <b> <0|1>`.
pub(crate) unsafe fn spawn_region(r: Rt, sound: bool) {
    let Some(exe) = find_studio_exe() else { return };
    let args = [
        "--region".to_string(),
        r.0.to_string(),
        r.1.to_string(),
        r.2.to_string(),
        r.3.to_string(),
        if sound { "1" } else { "0" }.to_string(),
    ];
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let _ = rustdows_common::launch::executable_args(&exe, &refs);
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
        assert_eq!(decode_done(&[b'R', b'D', b'R', b'C', 0, 100, 0, 0, 0, b'a', b'b']), None);
        assert_eq!(decode_done(&[b'R', b'D', b'R', b'C', 0, 0, 0, 0, 0, 0xFF]), None);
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

        let bad = CopyData { dw: 0x1234, cb: wire.len() as u32, p: wire.as_ptr() };
        assert!(!unsafe { handle_bar_copydata(&bad as *const CopyData as LPARAM) });
        assert!(super::super::DONE.lock().unwrap().take().is_none());
    }
}
