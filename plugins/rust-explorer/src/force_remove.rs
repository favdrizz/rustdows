//! Low-level safe force-delete engine: attribute clearing, owner/DACL grant, POSIX
//! delete-on-close immediate unlink (`FileDispositionInfoEx`), reparse-point-safe
//! recursive removal, safe process force-unlock retry, and single-UAC `--force-delete`
//! helper mode. Zero kernel drivers and zero foreign handle-table injection.
use std::{
    env,
    ffi::OsStr,
    fs,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
        ERROR_SUCCESS, GENERIC_ALL, HANDLE, INVALID_HANDLE_VALUE, LocalFree, LUID,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        ACL, AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, IsValidSid, LookupPrivilegeValueW,
        LUID_AND_ATTRIBUTES, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        SE_PRIVILEGE_ENABLED, SECURITY_MAX_SID_SIZE, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION,
        TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser, GetTokenInformation,
    },
    Security::Authorization::{
        EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_FILE_OBJECT, SetEntriesInAclW,
        SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    },
    Storage::FileSystem::{
        CreateFileW, DELETE, DeleteFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
        FileDispositionInfo, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
        RemoveDirectoryW, SetFileAttributesW, SetFileInformationByHandle,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken, WaitForSingleObject},
    UI::{Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW}, WindowsAndMessaging::SW_HIDE},
};
use rustdows_common::tf;

const FILE_DISPOSITION_INFO_EX_CLASS: i32 = 21;
const FILE_DISPOSITION_FLAG_DELETE: u32 = 0x1;
const FILE_DISPOSITION_FLAG_POSIX_SEMANTICS: u32 = 0x2;
const FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE: u32 = 0x10;
const STUBBORN_ATTRS: u32 = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
const NO_INHERITANCE: u32 = 0;

#[repr(C)]
struct FileDispositionInfoEx {
    flags: u32,
}

#[repr(C)]
struct UserSidBuffer {
    user: TOKEN_USER,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}

#[derive(Debug)]
pub(crate) enum ForceError {
    Cancelled,
    NeedsElevation(String),
    Io(String),
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Rejects bare drive roots, `This PC`, the Recycle Bin virtual address, portable shell paths,
/// and relative/rootless paths so force-delete can never wipe an unintended root.
pub(crate) fn is_safe_target(p: &Path) -> bool {
    p.has_root()
        && p.parent().is_some()
        && p.file_name().is_some()
        && !crate::finding::is_drive_root(p)
        && p.as_os_str() != crate::THIS_PC
        && !crate::desktop::is_bin(p)
        && !crate::sh::is_portable(&p.to_path_buf())
}

pub(crate) fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret = 0u32;
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elev).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        ) != 0
            && elev.TokenIsElevated != 0
    }
}

fn enable_privilege(token: HANDLE, name: &str) {
    let mut luid = LUID::default();
    let wname = wide_str(name);
    if unsafe { LookupPrivilegeValueW(ptr::null(), wname.as_ptr(), &mut luid) } == 0 {
        return;
    }
    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
    };
    unsafe {
        AdjustTokenPrivileges(token, 0, &tp, 0, ptr::null_mut(), ptr::null_mut());
    }
}

/// Enables ownership/restore/backup privileges when running in the elevated `--force-delete` helper.
pub(crate) fn enable_admin_privileges() {
    if !is_elevated() {
        return;
    }
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let th = token.as_raw_handle();
        for priv_name in ["SeTakeOwnershipPrivilege", "SeRestorePrivilege", "SeBackupPrivilege"] {
            enable_privilege(th, priv_name);
        }
    }
}

/// Clears Read-Only, Hidden, and System attributes on `p` (works on extended-length paths).
pub(crate) fn clear_attrs(p: &Path) {
    let long = crate::jobs::long_path(p);
    let attrs = unsafe { GetFileAttributesW(long.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || attrs & STUBBORN_ATTRS == 0 {
        return;
    }
    let next = if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        (attrs & !STUBBORN_ATTRS).max(FILE_ATTRIBUTE_DIRECTORY)
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    unsafe {
        SetFileAttributesW(long.as_ptr(), next);
    }
}

/// Grants `GENERIC_ALL | DELETE` to the current user SID on `p` (taking ownership first when elevated).
pub(crate) fn grant_delete_dacl(p: &Path) -> bool {
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut buf = UserSidBuffer {
            user: TOKEN_USER::default(),
            storage: [0; SECURITY_MAX_SID_SIZE as usize],
        };
        let mut len = 0u32;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut buf).cast(),
            size_of::<UserSidBuffer>() as u32,
            &mut len,
        ) == 0
        {
            return false;
        }
        let sid = buf.user.User.Sid;
        if sid.is_null() || IsValidSid(sid) == 0 {
            return false;
        }
        let mut long = crate::jobs::long_path(p);
        if is_elevated() {
            let _ = SetNamedSecurityInfoW(
                long.as_mut_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                sid,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
            );
        }
        let ea = EXPLICIT_ACCESS_W {
            grfAccessPermissions: GENERIC_ALL | DELETE,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: sid.cast(),
            },
        };
        let mut new_acl: *mut ACL = ptr::null_mut();
        if SetEntriesInAclW(1, &ea, ptr::null(), &mut new_acl) != ERROR_SUCCESS || new_acl.is_null() {
            return false;
        }
        let rc = SetNamedSecurityInfoW(
            long.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            new_acl,
            ptr::null(),
        );
        LocalFree(new_acl.cast());
        rc == ERROR_SUCCESS
    }
}

fn is_not_found_code(code: Option<i32>) -> bool {
    matches!(code, Some(c) if c == ERROR_FILE_NOT_FOUND as i32 || c == ERROR_PATH_NOT_FOUND as i32)
}

fn try_remove_once(p: &Path, is_dir: bool) -> std::io::Result<()> {
    clear_attrs(p);
    let long = crate::jobs::long_path(p);
    let h = unsafe {
        CreateFileW(
            long.as_ptr(),
            DELETE | FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if h != INVALID_HANDLE_VALUE && !h.is_null() {
        let handle = unsafe { OwnedHandle::from_raw_handle(h) };
        let ex = FileDispositionInfoEx {
            flags: FILE_DISPOSITION_FLAG_DELETE
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        };
        let ok_ex = unsafe {
            SetFileInformationByHandle(
                handle.as_raw_handle(),
                FILE_DISPOSITION_INFO_EX_CLASS,
                (&raw const ex).cast(),
                size_of::<FileDispositionInfoEx>() as u32,
            ) != 0
        };
        if ok_ex {
            return Ok(());
        }
        let del: u8 = 1;
        let ok_basic = unsafe {
            SetFileInformationByHandle(
                handle.as_raw_handle(),
                FileDispositionInfo,
                (&raw const del).cast(),
                size_of::<u8>() as u32,
            ) != 0
        };
        if ok_basic {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        drop(handle);
        if is_not_found_code(err.raw_os_error()) {
            return Ok(());
        }
        // Only fall through to classic Win32 remove for unsupported info class / invalid param.
        let code = err.raw_os_error().unwrap_or_default();
        if crate::in_use::locked(code) || code == ERROR_ACCESS_DENIED as i32 || code == ERROR_DIR_NOT_EMPTY as i32 {
            return Err(err);
        }
    }
    let ok = unsafe {
        if is_dir { RemoveDirectoryW(long.as_ptr()) } else { DeleteFileW(long.as_ptr()) }
    };
    if ok != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if is_not_found_code(err.raw_os_error()) {
        Ok(())
    } else {
        Err(err)
    }
}

/// Removes a single file, empty directory, or directory reparse point (never following it),
/// clearing read-only/system/hidden attributes and using NTFS POSIX immediate unlink.
pub(crate) fn remove_entry_posix(p: &Path, is_dir: bool) -> std::io::Result<()> {
    match try_remove_once(p, is_dir) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            let _ = grant_delete_dacl(p);
            clear_attrs(p);
            try_remove_once(p, is_dir)
        }
        Err(e) => Err(e),
    }
}

fn read_dir_forced(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let list = |d: &Path| -> std::io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(d)? {
            out.push(entry?.path());
        }
        Ok(out)
    };
    match list(dir) {
        Ok(v) => Ok(v),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            let _ = grant_delete_dacl(dir);
            clear_attrs(dir);
            list(dir)
        }
        Err(e) => Err(e),
    }
}

fn remove_leaf_with_unlock(p: &Path, is_dir: bool, cancel: &AtomicBool) -> Result<(), ForceError> {
    let mut unlocked = false;
    let mut saw_elev_needed = false;
    for attempt in 0..6 {
        if cancel.load(Relaxed) {
            return Err(ForceError::Cancelled);
        }
        match remove_entry_posix(p, is_dir) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let code = e.raw_os_error().unwrap_or_default();
                if crate::in_use::locked(code) || code == ERROR_DIR_NOT_EMPTY as i32 {
                    if !unlocked || attempt == 2 {
                        let rep = crate::in_use::force_unlock(p);
                        if rep.needs_elevation {
                            saw_elev_needed = true;
                        }
                        unlocked = true;
                        std::thread::sleep(Duration::from_millis(60));
                    } else {
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    continue;
                }
                if code == ERROR_ACCESS_DENIED as i32 && !is_elevated() {
                    return Err(ForceError::NeedsElevation(format!("{}: {e}", p.display())));
                }
                if saw_elev_needed && !is_elevated() {
                    return Err(ForceError::NeedsElevation(format!("{}: {e}", p.display())));
                }
                return Err(ForceError::Io(format!("{}: {e}", p.display())));
            }
        }
    }
    if saw_elev_needed && !is_elevated() {
        Err(ForceError::NeedsElevation(format!("{}: access denied", p.display())))
    } else {
        Err(ForceError::Io(format!("{}: still in use or not empty", p.display())))
    }
}

/// Recursively force-deletes `root` without ever traversing into `FILE_ATTRIBUTE_REPARSE_POINT`
/// directories (junctions/symlinks are unlinked themselves, leaving their target intact).
pub(crate) fn remove_tree_forced(root: &Path, cancel: &AtomicBool) -> Result<(), ForceError> {
    if cancel.load(Relaxed) {
        return Err(ForceError::Cancelled);
    }
    if !is_safe_target(root) {
        return Err(ForceError::Io(format!("{}: refused unsafe path", root.display())));
    }
    let long = crate::jobs::long_path(root);
    let attrs = unsafe { GetFileAttributesW(long.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        let err = std::io::Error::last_os_error();
        if is_not_found_code(err.raw_os_error()) {
            return Ok(());
        }
        if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) && !is_elevated() {
            return Err(ForceError::NeedsElevation(format!("{}: {err}", root.display())));
        }
        return Err(ForceError::Io(format!("{}: {err}", root.display())));
    }
    let is_reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
    if is_dir && !is_reparse {
        clear_attrs(root);
        let children = match read_dir_forced(root) {
            Ok(v) => v,
            Err(e) if is_not_found_code(e.raw_os_error()) => return Ok(()),
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) && !is_elevated() => {
                return Err(ForceError::NeedsElevation(format!("{}: {e}", root.display())));
            }
            Err(e) => return Err(ForceError::Io(format!("{}: {e}", root.display()))),
        };
        for child in children {
            remove_tree_forced(&child, cancel)?;
        }
    }
    remove_leaf_with_unlock(root, is_dir, cancel)
}

/// Launches elevated `rust-explorer.exe --force-delete <in> <out>` via a single UAC prompt.
pub(crate) fn run_elevated_force_delete(owner_hwnd: isize, paths: &[PathBuf], cancel: &AtomicBool) -> Result<(), String> {
    static NONCE: AtomicU64 = AtomicU64::new(1);
    if paths.is_empty() {
        return Ok(());
    }
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let id = format!("{}-{}", std::process::id(), NONCE.fetch_add(1, Relaxed));
    let tmp = env::temp_dir();
    let in_file = tmp.join(format!("rx-fdel-{id}.in"));
    let out_file = tmp.join(format!("rx-fdel-{id}.out"));
    let mut payload = String::new();
    for p in paths {
        payload.push_str(&p.to_string_lossy());
        payload.push('\n');
    }
    fs::write(&in_file, payload.as_bytes()).map_err(|e| e.to_string())?;
    let params = format!("--force-delete \"{}\" \"{}\"", in_file.display(), out_file.display());
    let (verb, file, args) = (wide_str("runas"), wide_str(&exe.to_string_lossy()), wide_str(&params));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: owner_hwnd as _,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..unsafe { std::mem::zeroed() }
    };
    let ok = unsafe { ShellExecuteExW(&mut sei) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        let _ = fs::remove_file(&in_file);
        let _ = fs::remove_file(&out_file);
        return Err(err.to_string());
    }
    if !sei.hProcess.is_null() {
        let proc_handle = unsafe { OwnedHandle::from_raw_handle(sei.hProcess) };
        while unsafe { WaitForSingleObject(proc_handle.as_raw_handle(), 50) } == WAIT_TIMEOUT {
            if cancel.load(Relaxed) {
                break;
            }
        }
        let _ = unsafe { WaitForSingleObject(proc_handle.as_raw_handle(), 0) } == WAIT_OBJECT_0;
    }
    let result_text = fs::read_to_string(&out_file).unwrap_or_default();
    let _ = fs::remove_file(&in_file);
    let _ = fs::remove_file(&out_file);
    let trimmed = result_text.trim();
    if trimmed == "OK" {
        Ok(())
    } else if trimmed.is_empty() {
        Err(tf!("Не удалось завершить принудительное удаление", "Could not finish force delete", tr: "Zorla silme tamamlanamadı", tw: "無法完成強制刪除").to_string())
    } else {
        Err(trimmed.to_string())
    }
}

/// Entry point for elevated `rust-explorer.exe --force-delete <in> <out>`.
pub(crate) fn run_elevated_cli(in_arg: Option<&OsStr>, out_arg: Option<&OsStr>) -> i32 {
    let (Some(in_path), Some(out_path)) = (in_arg.map(PathBuf::from), out_arg.map(PathBuf::from)) else {
        return 2;
    };
    crate::neutralize_cwd();
    enable_admin_privileges();
    let content = match fs::read_to_string(&in_path) {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::write(&out_path, format!("read manifest: {e}"));
            return 1;
        }
    };
    let cancel = AtomicBool::new(false);
    let mut errors = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if !is_safe_target(&p) {
            errors.push(format!("{}: refused unsafe path", p.display()));
            continue;
        }
        let _ = crate::in_use::force_unlock(&p);
        if let Err(e) = remove_tree_forced(&p, &cancel) {
            let msg = match e {
                ForceError::Cancelled => "cancelled".to_string(),
                ForceError::NeedsElevation(m) | ForceError::Io(m) => m,
            };
            errors.push(msg);
        }
    }
    if errors.is_empty() {
        let _ = fs::write(&out_path, "OK");
        0
    } else {
        let _ = fs::write(&out_path, errors.join("\n"));
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::process::CommandExt;

    fn tmp(tag: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("rx-fdel-{tag}-{}", std::process::id()));
        let _ = remove_tree_forced(&d, &AtomicBool::new(false));
        fs::create_dir_all(&d).unwrap();
        d
    }

    struct KillGuard(Vec<std::process::Child>);
    impl Drop for KillGuard {
        fn drop(&mut self) {
            for c in &mut self.0 {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    #[test]
    fn deletes_readonly_hidden_system_nested_tree_and_posix_shared_file() {
        let root = tmp("attrs");
        let sub = root.join("nested");
        fs::create_dir_all(&sub).unwrap();
        let ro_file = sub.join("locked_attrs.txt");
        let open_file = sub.join("posix_shared.txt");
        fs::write(&ro_file, b"readonly-system").unwrap();
        fs::write(&open_file, b"shared-delete").unwrap();
        unsafe {
            SetFileAttributesW(
                crate::jobs::long_path(&ro_file).as_ptr(),
                FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
            );
            SetFileAttributesW(
                crate::jobs::long_path(&sub).as_ptr(),
                FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM,
            );
        }
        // Hold open_file with FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&open_file)
            .unwrap();

        let res = remove_tree_forced(&root, &AtomicBool::new(false));
        assert!(res.is_ok(), "force delete failed: {res:?}");
        assert!(!root.exists(), "tree should be unlinked immediately even while shared handle is open");
        drop(held);
    }

    #[test]
    fn never_follows_directory_junction_and_refuses_drive_roots() {
        assert!(!is_safe_target(Path::new(r"C:\")));
        assert!(!is_safe_target(Path::new(r"D:\")));
        assert!(!is_safe_target(Path::new("relative")));
        assert!(!is_safe_target(Path::new(crate::THIS_PC)));

        let base = tmp("junc");
        let item = base.join("item");
        let target = base.join("target");
        fs::create_dir_all(&item).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), b"must stay").unwrap();
        let ok = std::process::Command::new("cmd")
            .creation_flags(0x0800_0000)
            .args(["/c", "mklink", "/J"])
            .arg(item.join("link"))
            .arg(&target)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "mklink /J");
        let res = remove_tree_forced(&item, &AtomicBool::new(false));
        assert!(res.is_ok(), "{res:?}");
        assert!(!item.exists());
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"must stay");
        let _ = remove_tree_forced(&base, &AtomicBool::new(false));
    }

    #[test]
    fn force_unlocks_and_deletes_file_locked_exclusively_by_child_process_and_cwd_locked_folder() {
        let base = tmp("lock");
        let lock_dir = base.join("held");
        let cwd_dir = base.join("cwd");
        fs::create_dir_all(&lock_dir).unwrap();
        fs::create_dir_all(&cwd_dir).unwrap();
        let locked_file = lock_dir.join("busy.bin");
        let ready = lock_dir.join("ready.flag");
        fs::write(&locked_file, b"held exclusively").unwrap();

        let ps_cmd = format!(
            "$fs=[System.IO.File]::Open('{}',[System.IO.FileMode]::Open,[System.IO.FileAccess]::ReadWrite,[System.IO.FileShare]::None); Set-Content -Path '{}' -Value '1'; Start-Sleep -Seconds 30; $fs.Close()",
            locked_file.to_string_lossy().replace('\'', "''"),
            ready.to_string_lossy().replace('\'', "''"),
        );
        let mut guard = KillGuard(Vec::new());
        let ps = std::process::Command::new("powershell.exe")
            .creation_flags(0x0800_0000)
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
            .spawn()
            .unwrap();
        guard.0.push(ps);
        let cmd = std::process::Command::new("cmd.exe")
            .creation_flags(0x0800_0000)
            .current_dir(&cwd_dir)
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .spawn()
            .unwrap();
        guard.0.push(cmd);

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(ready.exists(), "child locker did not start in time");

        // Confirm normal deletion fails with sharing violation first.
        let normal_file = fs::remove_file(&locked_file);
        assert!(normal_file.is_err(), "expected locked file removal to fail");
        let normal_dir = fs::remove_dir(&cwd_dir);
        assert!(normal_dir.is_err(), "expected CWD-locked directory removal to fail");

        let res = remove_tree_forced(&base, &AtomicBool::new(false));
        assert!(res.is_ok(), "remove_tree_forced failed: {res:?}");
        assert!(!base.exists(), "locked file and CWD-locked folder must be deleted");
    }
}
