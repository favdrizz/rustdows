//! Read-only Restart Manager + NTFS handle-PID lock lookup, polite WM_CLOSE for
//! confirmed ordinary windows, and safe confirmed force-unlock for non-protected
//! same-session processes. Zero foreign handle-table injection or VM access.
use std::{
    collections::HashMap,
    fs,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}},
    path::Path,
    ptr,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_MORE_DATA, ERROR_SUCCESS, FILETIME, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{GetLengthSid, IsValidSid, SECURITY_MAX_SID_SIZE, TOKEN_USER, TokenUser, TokenSessionId, GetTokenInformation, IsWellKnownSid, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation, TokenIntegrityLevel, WinMediumLabelSid},
    Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, OPEN_EXISTING},
    System::{RestartManager::*, Threading::{GetCurrentProcess, GetProcessId, GetProcessTimes, IsProcessCritical, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject}},
    UI::WindowsAndMessaging::*,
};
use rustdows_common::window_list;

const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_PROCESS_IDS_USING_FILE_INFORMATION: i32 = 47;
const STATUS_INFO_LENGTH_MISMATCH: i32 = -1073741820; // 0xC0000004

#[repr(C)]
struct IoStatusBlock {
    status: isize,
    information: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationFile(
        file_handle: HANDLE,
        io_status_block: *mut IoStatusBlock,
        file_information: *mut core::ffi::c_void,
        length: u32,
        file_information_class: i32,
    ) -> i32;
}

const PROTECTED_EXES: &[&str] = &[
    "system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "sihost.exe",
    "taskhostw.exe",
    "ctfmon.exe",
    "fontdrvhost.exe",
    "topbar.exe",
    "rs-shell.exe",
    "rs-launcher.exe",
    "rust-explorer.exe",
];

fn is_protected_exe(exe_name: &str) -> bool {
    let name = exe_name.rsplit(['\\', '/']).next().unwrap_or(exe_name);
    PROTECTED_EXES.iter().any(|p| p.eq_ignore_ascii_case(name))
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub pid: u32,
    /// Raw creation FILETIME, not rounded to seconds.
    pub born: u64,
}

#[derive(PartialEq, Eq)]
struct Account {
    session: u32,
    sid: Vec<u8>,
}

// TokenUser's SID points into the buffer returned by Windows. Copy its bytes before moving the buffer.
#[repr(C)]
struct UserBuffer {
    user: TOKEN_USER,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}

fn session_id(process: HANDLE) -> Option<u32> {
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 { return None; }
        let token = OwnedHandle::from_raw_handle(token);
        let (mut session, mut len) = (0u32, 0u32);
        let n = size_of::<u32>() as u32;
        if GetTokenInformation(token.as_raw_handle(), TokenSessionId, (&raw mut session).cast(), n, &mut len) == 0 || len != n {
            return None;
        }
        Some(session)
    }
}

fn same_session(process: HANDLE) -> bool {
    match (session_id(process), session_id(unsafe { GetCurrentProcess() })) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn account(process: HANDLE) -> Option<Account> {
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 { return None; }
        let token = OwnedHandle::from_raw_handle(token);
        let (mut session, mut len) = (0u32, 0u32);
        let n = size_of::<u32>() as u32;
        if GetTokenInformation(token.as_raw_handle(), TokenSessionId, (&raw mut session).cast(), n, &mut len) == 0 || len != n {
            return None;
        }
        let mut buf = UserBuffer { user: TOKEN_USER::default(), storage: [0; SECURITY_MAX_SID_SIZE as usize] };
        if GetTokenInformation(token.as_raw_handle(), TokenUser, (&raw mut buf).cast(), size_of::<UserBuffer>() as u32, &mut len) == 0 {
            return None;
        }
        let sid = buf.user.User.Sid;
        if sid.is_null() || IsValidSid(sid) == 0 { return None; }
        let bytes = GetLengthSid(sid);
        if bytes == 0 || bytes > SECURITY_MAX_SID_SIZE { return None; }
        Some(Account { session, sid: std::slice::from_raw_parts(sid.cast::<u8>(), bytes as usize).to_vec() })
    }
}

fn process_image_name(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 { return None; }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Some(full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string())
}

fn process_born(h: HANDLE) -> Option<u64> {
    unsafe {
        let (mut created, mut exit, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        if GetProcessTimes(h, &mut created, &mut exit, &mut kernel, &mut user) == 0 { return None; }
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

fn open_identity(pid: u32) -> Option<(Identity, OwnedHandle)> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() { return None; }
        let handle = OwnedHandle::from_raw_handle(h);
        if GetProcessId(h) != pid { return None; }
        let born = process_born(h)?;
        Some((Identity { pid, born }, handle))
    }
}

impl Identity {
    /// Keep a window owner's identity pinned while acting on a Restart Manager result.
    /// No terminate access. A reused PID, another account or another session is ineligible.
    pub fn user_process(self) -> Option<OwnedHandle> {
        let (id, handle) = open_identity(self.pid)?;
        let h = handle.as_raw_handle();
        if self != id || self.born == 0 || account(h)? != account(unsafe { GetCurrentProcess() })? { return None; }
        (unsafe { WaitForSingleObject(h, 0) } == WAIT_TIMEOUT).then_some(handle)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Owner {
    pub name: String,
    pub id: Identity,
    window: isize,
    pub can_close: bool,
    pub can_force: bool,
    pub needs_elevation: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ForceUnlockReport {
    pub closed: usize,
    pub needs_elevation: bool,
}

fn main_window(h: HWND, pid: u32) -> bool {
    let mut current = 0;
    unsafe {
        if GetWindowThreadProcessId(h, &mut current) == 0 || current != pid || IsWindowVisible(h) == 0 { return false; }
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        window_list::app_style(ex) && ex & WS_EX_NOACTIVATE == 0
            && window_list::owner_allows(!GetWindow(h, GW_OWNER).is_null(), ex)
            && window_list::listed(GetWindowTextLengthW(h) > 0, ex, GetWindowLongW(h, GWL_STYLE) as u32)
    }
}

fn find_window(pid: u32) -> isize {
    unsafe extern "system" fn visit(h: HWND, data: isize) -> i32 {
        let (pid, found) = unsafe { &mut *(data as *mut (u32, isize)) };
        if !main_window(h, *pid) { return 1; }
        *found = h as isize;
        0
    }
    let mut target = (pid, 0isize);
    unsafe { EnumWindows(Some(visit), (&raw mut target) as isize); }
    target.1
}

fn is_critical(process: HANDLE) -> bool {
    let mut critical = 0;
    unsafe { IsProcessCritical(process, &mut critical) == 0 || critical != 0 }
}

fn ordinary(process: &OwnedHandle) -> bool {
    unsafe {
        let h = process.as_raw_handle();
        let mut token = ptr::null_mut();
        if is_critical(h) || OpenProcessToken(h, TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let (mut elevated, mut used) = (0u32, 0u32);
        let mut label = [0usize; 32];
        GetTokenInformation(token.as_raw_handle(), TokenElevation, (&raw mut elevated).cast(), 4, &mut used) != 0 && elevated == 0
            && GetTokenInformation(token.as_raw_handle(), TokenIntegrityLevel, label.as_mut_ptr().cast(), size_of_val(&label) as u32, &mut used) != 0
            && IsWellKnownSid((*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid, WinMediumLabelSid) != 0
    }
}

fn can_target(pid: u32, kind: RM_APP_TYPE) -> bool {
    pid != 0 && pid != std::process::id() && (kind == RmMainWindow || kind == RmOtherWindow)
}

fn can_force_kind(kind: Option<RM_APP_TYPE>) -> bool {
    kind.is_none_or(|k| k != RmService && k != RmCritical && k != RmExplorer)
}

fn probe_terminate_access(pid: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            let _owned = OwnedHandle::from_raw_handle(h);
            return false;
        }
        GetLastError() == ERROR_ACCESS_DENIED
    }
}

impl Owner {
    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        Self { name: String::from("Editor"), id: Identity { pid: 0, born: 0 }, window: 1, can_close: true, can_force: true, needs_elevation: false }
    }

    #[cfg(test)]
    pub(crate) fn sample_windowless() -> Self {
        Self { name: String::from("Background Helper"), id: Identity { pid: 1234, born: 1 }, window: 0, can_close: false, can_force: true, needs_elevation: false }
    }

    fn build(id: Identity, display_name: Option<String>, rm_kind: Option<RM_APP_TYPE>) -> Self {
        let mut result = Self {
            name: display_name.unwrap_or_else(|| format!("PID {}", id.pid)),
            id,
            window: 0,
            can_close: false,
            can_force: false,
            needs_elevation: false,
        };
        if id.pid <= 4 || id.pid == std::process::id() {
            return result;
        }
        let Some((live_id, process)) = open_identity(id.pid) else {
            // If we cannot even query the process, it might be elevated/protected; don't force blindly.
            return result;
        };
        if id.born != 0 && id.born != live_id.born {
            return result;
        }
        result.id = live_id;
        let h = process.as_raw_handle();
        let exe = process_image_name(h);
        if result.name.starts_with("PID ") {
            if let Some(ref e) = exe {
                result.name = e.clone();
            }
        }
        let protected = exe.as_deref().is_some_and(is_protected_exe);
        let polite_target = rm_kind.is_none_or(|k| can_target(live_id.pid, k));
        if polite_target && !protected && live_id.user_process().is_some() {
            result.window = find_window(live_id.pid);
            result.can_close = result.window != 0 && ordinary(&process);
        }
        if can_force_kind(rm_kind) && !protected && same_session(h) && !is_critical(h) {
            result.can_force = true;
            result.needs_elevation = probe_terminate_access(live_id.pid);
        }
        result
    }

    fn from_info(info: &RM_PROCESS_INFO) -> Self {
        let ticks = info.Process.ProcessStartTime;
        let id = Identity {
            pid: info.Process.dwProcessId,
            born: (u64::from(ticks.dwHighDateTime) << 32) | u64::from(ticks.dwLowDateTime),
        };
        let raw_name = String::from_utf16_lossy(info.strAppName.split(|&v| v == 0).next().unwrap_or_default());
        let name = (!raw_name.is_empty()).then_some(raw_name);
        Self::build(id, name, Some(info.ApplicationType))
    }

    fn from_pid(pid: u32) -> Self {
        Self::build(Identity { pid, born: 0 }, None, None)
    }

    pub fn has_window(&self) -> bool { self.window != 0 }

    pub fn switch_to(&self) -> bool {
        let Some(_process) = self.id.user_process() else { return false };
        let h = self.window as HWND;
        if !main_window(h, self.id.pid) { return false; }
        unsafe {
            if IsIconic(h) != 0 { ShowWindowAsync(h, SW_RESTORE); }
            SetForegroundWindow(h) != 0
        }
    }

    /// Called only after the second click. Never retarget a replacement window.
    pub fn request_close(&self) -> bool {
        if !self.can_close || self.id.pid == std::process::id() { return false; }
        let Some(process) = self.id.user_process() else { return false };
        let h = self.window as HWND;
        ordinary(&process) && main_window(h, self.id.pid) && unsafe { PostMessageW(h, WM_CLOSE, 0, 0) != 0 }
    }
}

/// Uses `NtQueryInformationFile(..., FileProcessIdsUsingFileInformation)` on our own
/// `FILE_READ_ATTRIBUTES` handle to list PIDs holding `path` (including CWD locks on empty folders).
fn nt_pids_for_one(path: &Path) -> Vec<u32> {
    let wide = crate::jobs::long_path(path);
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Vec::new();
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(h) };
    let self_pid = std::process::id();
    let mut cap = 64usize;
    while cap <= 4096 {
        let mut buf = vec![0usize; cap];
        let mut iosb = IoStatusBlock { status: 0, information: 0 };
        let st = unsafe {
            NtQueryInformationFile(
                handle.as_raw_handle(),
                &mut iosb,
                buf.as_mut_ptr().cast(),
                (buf.len() * size_of::<usize>()) as u32,
                FILE_PROCESS_IDS_USING_FILE_INFORMATION,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            cap *= 2;
            continue;
        }
        if st < 0 {
            return Vec::new();
        }
        let count = (buf[0] as u32 as usize).min(buf.len().saturating_sub(1));
        return buf[1..=count]
            .iter()
            .filter_map(|&raw| u32::try_from(raw).ok())
            .filter(|&pid| pid != 0 && pid != self_pid)
            .collect();
    }
    Vec::new()
}

fn collect_nt_pids(path: &Path, deadline: Instant) -> Vec<u32> {
    let mut pids = nt_pids_for_one(path);
    let mut visited = 0usize;
    fn walk(dir: &Path, out: &mut Vec<u32>, visited: &mut usize, deadline: Instant) {
        if *visited >= 256 || Instant::now() >= deadline { return; }
        let Ok(meta) = fs::symlink_metadata(dir) else { return };
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return; }
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if *visited >= 256 || Instant::now() >= deadline { break; }
            *visited += 1;
            let p = entry.path();
            out.extend(nt_pids_for_one(&p));
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&p, out, visited, deadline);
            }
        }
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0) {
        walk(path, &mut pids, &mut visited, deadline);
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

pub(crate) fn has_lockers(path: &Path) -> bool {
    !collect_nt_pids(path, Instant::now() + Duration::from_millis(200)).is_empty()
}

// RM accepts files, not directories. Keep folder lookups short and never follow junctions.
fn resources(path: &Path, files: &mut Vec<Vec<u16>>, deadline: Instant) {
    let Ok(meta) = fs::symlink_metadata(path) else { return };
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return; }
    if meta.is_dir() {
        let Ok(entries) = fs::read_dir(path) else { return };
        for entry in entries.flatten() {
            if files.len() >= 512 || Instant::now() >= deadline { break; }
            resources(&entry.path(), files, deadline);
        }
    } else {
        files.push(path.as_os_str().encode_wide().chain([0]).collect());
    }
}

struct Session(u32);
impl Drop for Session {
    fn drop(&mut self) { unsafe { RmEndSession(self.0); } }
}

fn query_rm(path: &Path, deadline: Instant) -> Vec<RM_PROCESS_INFO> {
    let mut files = Vec::new();
    resources(path, &mut files, deadline);
    if files.is_empty() || Instant::now() >= deadline { return Vec::new(); }
    let paths: Vec<_> = files.iter().map(|file| file.as_ptr()).collect();
    let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
    let mut handle = 0;
    unsafe {
        if RmStartSession(&mut handle, 0, key.as_mut_ptr()) != ERROR_SUCCESS { return Vec::new(); }
        let _session = Session(handle);
        if Instant::now() >= deadline || RmRegisterResources(handle, paths.len() as u32, paths.as_ptr(), 0, ptr::null(), 0, ptr::null()) != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut infos = vec![RM_PROCESS_INFO::default(); 8];
        while Instant::now() < deadline {
            let (mut needed, mut count, mut reasons) = (0, infos.len() as u32, 0);
            match RmGetList(handle, &mut needed, &mut count, infos.as_mut_ptr(), &mut reasons) {
                ERROR_MORE_DATA if needed as usize > infos.len() => infos.resize(needed as usize, RM_PROCESS_INFO::default()),
                ERROR_SUCCESS => {
                    infos.truncate(count as usize);
                    infos.sort_by_key(|info| info.Process.dwProcessId);
                    infos.dedup_by_key(|info| info.Process.dwProcessId);
                    return infos;
                }
                _ => break,
            }
        }
    }
    Vec::new()
}

fn query(path: &Path, deadline: Instant) -> Vec<Owner> {
    let mut by_pid: HashMap<u32, Owner> = HashMap::new();
    for pid in collect_nt_pids(path, deadline) {
        if Instant::now() >= deadline { break; }
        by_pid.insert(pid, Owner::from_pid(pid));
    }
    if Instant::now() < deadline {
        for info in query_rm(path, deadline) {
            if Instant::now() >= deadline { break; }
            let pid = info.Process.dwProcessId;
            if pid == 0 || pid == std::process::id() { continue; }
            by_pid.insert(pid, Owner::from_info(&info));
        }
    }
    let mut owners: Vec<Owner> = by_pid.into_values().collect();
    owners.sort_by_key(|o| o.id.pid);
    owners
}

/// Closes/terminates non-protected same-session processes holding `path` open.
/// Called only after explicit user Force Delete confirmation.
pub(crate) fn force_unlock(path: &Path) -> ForceUnlockReport {
    let mut report = ForceUnlockReport::default();
    let owners = query(path, Instant::now() + Duration::from_millis(1500));
    for owner in owners {
        if !owner.can_force {
            if owner.needs_elevation {
                report.needs_elevation = true;
            }
            continue;
        }
        let Some((live_id, query_handle)) = open_identity(owner.id.pid) else { continue };
        if live_id != owner.id { continue; }
        let qh = query_handle.as_raw_handle();
        let protected = process_image_name(qh).as_deref().is_some_and(is_protected_exe);
        if protected || !same_session(qh) || is_critical(qh) {
            continue;
        }
        // Try polite WM_CLOSE first when the process owns a normal app window.
        if owner.window != 0 && main_window(owner.window as HWND, owner.id.pid) {
            unsafe { PostMessageW(owner.window as HWND, WM_CLOSE, 0, 0) };
            if unsafe { WaitForSingleObject(qh, 300) } == WAIT_OBJECT_0 {
                report.closed += 1;
                continue;
            }
        }
        if unsafe { WaitForSingleObject(qh, 0) } != WAIT_TIMEOUT {
            report.closed += 1;
            continue;
        }
        let h_term = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, owner.id.pid) };
        if h_term.is_null() {
            if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
                report.needs_elevation = true;
            }
            continue;
        }
        let term_handle = unsafe { OwnedHandle::from_raw_handle(h_term) };
        let th = term_handle.as_raw_handle();
        // Re-verify process start time on the terminate handle before terminating to guard against PID reuse.
        if process_born(th) != Some(owner.id.born) || !same_session(th) || is_critical(th) {
            continue;
        }
        if unsafe { TerminateProcess(th, 1) } != 0 {
            let _ = unsafe { WaitForSingleObject(th, 2000) };
            report.closed += 1;
        }
    }
    report
}

pub(super) fn lookup(path: &Path, deadline: Instant) -> mpsc::Receiver<Vec<Owner>> {
    // A system call itself cannot be interrupted. Drop late answers and never stack blocked sessions.
    static ACTIVE: Mutex<()> = Mutex::new(());
    let (tx, rx) = mpsc::channel();
    let path = path.to_owned();
    let _ = std::thread::Builder::new().spawn(move || {
        let Ok(_busy) = ACTIVE.try_lock() else { return };
        let owners = query(&path, deadline);
        if Instant::now() < deadline { let _ = tx.send(owners); }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_target_self_services_or_the_system_shell() {
        let other = std::process::id() + 1;
        assert!(can_target(other, RmMainWindow));
        assert!(!can_target(std::process::id(), RmMainWindow));
        for kind in [RmService, RmCritical, RmExplorer, RmUnknownApp, RmConsole] {
            assert!(!can_target(other, kind));
        }
    }

    #[test]
    fn protected_processes_are_never_targeted() {
        for exe in [
            "system",
            "csrss.exe",
            "dwm.exe",
            "explorer.exe",
            "EXPLORER.EXE",
            "topbar.exe",
            "rs-shell.exe",
            "rs-launcher.exe",
            "rust-explorer.exe",
            r"C:\Windows\System32\svchost.exe",
        ] {
            assert!(is_protected_exe(exe), "{exe} must be protected");
        }
        for exe in ["nvcontainer.exe", "cmd.exe", "powershell.exe", "notepad.exe"] {
            assert!(!is_protected_exe(exe), "{exe} should remain unlockable");
        }
    }

    #[test]
    fn verify_creation_time_even_if_the_pid_and_user_still_match() {
        let (id, _handle) = open_identity(std::process::id()).unwrap();
        assert!(id.user_process().is_some());
        assert!(Identity { born: id.born + 1, ..id }.user_process().is_none());
    }
}
