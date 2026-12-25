//! topbar: the look files in %ProgramData%\Rustdows. The bar runs elevated, so the ones it creates are read-only to the
//! user's other programs; Settings (rust-settings) changes the look too, so users may modify them atomically.

fn grant_modify_acl(dir: &std::path::Path, name: &str, icacls: &std::path::Path) {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt};
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, GetFileInformationByHandle};
    let f = dir.join(name);
    // a plain file with one name only: never through a symlink or a hard link. The handle stays open (no delete
    // sharing) while icacls runs, so the name cannot be swapped for a link in between.
    let Ok(held) = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&f) else { return };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let read = unsafe { GetFileInformationByHandle(held.as_raw_handle() as _, &mut info) } != 0;
    if read && info.nNumberOfLinks == 1 && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && held.metadata().is_ok_and(|m| m.is_file()) {
        let _ = std::process::Command::new(icacls).arg(&f).args(["/grant", "*S-1-5-32-545:(M)"]).creation_flags(0x0800_0000 /* CREATE_NO_WINDOW */).output();
    }
}

pub(crate) fn let_users_write() {
    let Some(dir) = rustdows_common::style::data_dir() else { return };
    let icacls = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join(r"System32\icacls.exe");
    std::thread::spawn(move || {
        for name in rustdows_common::style::SHARED_FILES {
            grant_modify_acl(&dir, name, &icacls);
        }
    });
}

/// Ensures a newly created shared file is immediately modifiable by non-elevated Settings apps.
pub(crate) fn ensure_file_acl(name: &'static str) {
    let Some(dir) = rustdows_common::style::data_dir() else { return };
    let icacls = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join(r"System32\icacls.exe");
    std::thread::spawn(move || grant_modify_acl(&dir, name, &icacls));
}
