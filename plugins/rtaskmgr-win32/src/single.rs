//! Один экземпляр диспетчера задач: второй запуск поднимает уже открытое окно, а не открывает второе.
//! Ключ — именованный мьютекс в сеансе (`Local\`); окно ищем по свойству окна, а если экземпляр старой
//! сборки — по заголовку. Ни то, ни другое не требует доступа к чужому процессу: перезапуск с правами
//! администратора идёт через границу целостности (UAC), где `OpenProcess` уже не работает.
use std::{
    mem, ptr,
    sync::atomic::{AtomicIsize, Ordering},
};
use winapi::{
    shared::{
        minwindef::{BOOL, FALSE, LPARAM, TRUE},
        windef::HWND,
        winerror::ERROR_ALREADY_EXISTS,
    },
    um::{
        errhandlingapi::GetLastError,
        handleapi::CloseHandle,
        processthreadsapi::GetCurrentProcessId,
        synchapi::CreateMutexW,
        winnt::HANDLE,
        winuser::*,
    },
};

/// Мьютекс в пространстве имён сеанса: у каждого пользователя свой диспетчер задач, и это правильно.
const MUTEX: &str = "Local\\RTaskMgr-SingleInstance";
/// Сообщение «покажи окно»: его посылает второй запуск первому.
const ACTIVATE: &str = "RTaskMgr-Activate-Window";
/// Свойство главного окна — метка, по которой второй запуск находит окно первого, не трогая его процесс.
const MARK: &str = "RTaskMgr-Main-Window";

/// Дескриптор мьютекса живёт до конца процесса — систему сама закроет его при выходе.
static HELD: AtomicIsize = AtomicIsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn claim_named(name: &str) -> bool {
    unsafe {
        let h = CreateMutexW(ptr::null_mut(), FALSE, wide(name).as_ptr());
        let err = GetLastError();
        if h.is_null() {
            // ERROR_ACCESS_DENIED: мьютекс создан процессом с более высокими правами (запуск через UAC) —
            // значит, экземпляр уже есть, и мы не имеем права даже открыть его объект.
            return false;
        }
        if err == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return false;
        }
        HELD.store(h as isize, Ordering::SeqCst);
        true
    }
}

/// True when another instance holds `MUTEX` without acquiring or holding it in the caller.
pub fn is_already_running() -> bool {
    is_named_running(MUTEX)
}

fn is_named_running(name: &str) -> bool {
    unsafe {
        let h = winapi::um::synchapi::OpenMutexW(0x0010_0000 /* SYNCHRONIZE */, FALSE, wide(name).as_ptr());
        if !h.is_null() {
            CloseHandle(h);
            true
        } else {
            GetLastError() == 5 // ERROR_ACCESS_DENIED: held by elevated instance
        }
    }
}

/// true — мы единственный экземпляр; false — диспетчер задач уже запущен (в этом же сеансе).
pub fn claim() -> bool {
    claim_named(MUTEX)
}

/// Помечает главное окно свойством: так его находит второй запуск, даже если первый работает с правами
/// администратора (чужой процесс тогда недоступен, а свойство окна — доступно).
pub fn mark_window(hwnd: HWND) {
    unsafe { SetPropW(hwnd, wide(MARK).as_ptr(), 1 as HANDLE) };
}

struct Find {
    me: u32,
    found: HWND,
}

unsafe extern "system" fn find_cb(hwnd: HWND, l: LPARAM) -> BOOL {
    unsafe {
        let f = &mut *(l as *mut Find);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != f.me && !GetPropW(hwnd, wide(MARK).as_ptr()).is_null() {
            f.found = hwnd;
            return FALSE; // нашли — обход заканчиваем
        }
        TRUE
    }
}

/// Поднимает окно уже запущенного экземпляра: разворачивает из трея/с панели задач и отдаёт фокус.
/// false — окно не нашлось (например, первый экземпляр ещё стартует) — тогда просто выходим.
pub fn activate_existing(title: &str) -> bool {
    let me = unsafe { GetCurrentProcessId() };
    let mut f = Find { me, found: ptr::null_mut() };
    unsafe { EnumWindows(Some(find_cb), &mut f as *mut Find as LPARAM) };
    // помеченного окна нет (экземпляр старой сборки) — берём по заголовку
    let hwnd = if f.found.is_null() { unsafe { FindWindowW(ptr::null(), wide(title).as_ptr()) } } else { f.found };
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 {
            AllowSetForegroundWindow(pid);
        }
        // Wake the existing window in one step (no pre-ShowWindow double-open and no FlashWindowEx blink).
        // Fall back to ShowWindow only if UIPI blocks PostMessageW (e.g. an older build without the filter).
        let m = RegisterWindowMessageW(wide(ACTIVATE).as_ptr());
        if m != 0 && PostMessageW(hwnd, m, 0, 0) != 0 {
            return true;
        }
        ShowWindow(hwnd, if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
        SetForegroundWindow(hwnd);
    }
    true
}

/// Идентификатор сообщения «покажи окно» для уже работающего экземпляра. 0 — не зарегистрировалось.
pub fn activate_message() -> u32 {
    unsafe { RegisterWindowMessageW(wide(ACTIVATE).as_ptr()) }
}

/// After a display change (e.g. RDP), we can find the normal window at the minimized coordinates
/// (-32000, -32000). SW_RESTORE alone then succeeds without showing any pixels.
/// Check the restored HWND against all monitors, including those left of the primary.
pub fn ensure_on_screen(hwnd: HWND) {
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0
            || !MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_null() {
            return;
        }
        let mut r = mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 || r.right <= r.left || r.bottom <= r.top {
            return;
        }
        let place = rustdows_common::place::centered(r.right - r.left, r.bottom - r.top);
        SetWindowPos(hwnd, ptr::null_mut(), place.x, place.y, place.w, place.h, SWP_NOACTIVATE | SWP_NOZORDER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recover_stranded_rdp_window_without_moving_usable_windows() {
        unsafe {
            // A real top-level window, isolated from the running Task Manager and its settings.
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, wide("STATIC").as_ptr(), ptr::null(),
                WS_OVERLAPPEDWINDOW, -32000, -32000, 860, 560, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            assert!(!hwnd.is_null());
            struct TestWindow(HWND);
            impl Drop for TestWindow {
                fn drop(&mut self) { unsafe { DestroyWindow(self.0); } }
            }
            let _window = TestWindow(hwnd);
            let bounds = || {
                let mut r = mem::zeroed();
                assert_ne!(GetWindowRect(hwnd, &mut r), 0);
                (r.left, r.top, r.right, r.bottom)
            };
            let offscreen = bounds();
            ensure_on_screen(hwnd);
            assert_eq!(bounds(), offscreen, "hidden tray window must stay put");
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, ptr::null_mut(), -32000, -32000, 860, 560, SWP_NOZORDER | SWP_NOACTIVATE);
            assert!(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_null());
            ensure_on_screen(hwnd);
            assert!(!MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_null(), "RDP restore left the window at {:?}", bounds());
            let (x, y, _, _) = bounds();
            SetWindowPos(hwnd, ptr::null_mut(), x + 12, y + 9, 420, 300, SWP_NOZORDER | SWP_NOACTIVATE);
            let good = bounds();
            ensure_on_screen(hwnd);
            assert_eq!(bounds(), good);
            ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            ensure_on_screen(hwnd);
            assert_ne!(IsIconic(hwnd), 0);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, ptr::null_mut(), -32000, -32000, 4200, 2500, SWP_NOZORDER | SWP_NOACTIVATE);
            ensure_on_screen(hwnd);
            assert!(!MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_null());
        }
    }

    #[test]
    fn mutex_is_taken_only_once() {
        // своё имя на процесс: не мешаем настоящему диспетчеру, если он запущен
        let name = format!("Local\\RTaskMgr-Test-{}", std::process::id());
        assert!(claim_named(&name), "первый запрос должен взять мьютекс");
        assert!(!claim_named(&name), "второй запрос должен увидеть занятый мьютекс");
    }

    #[test]
    fn is_already_running_probes_without_holding_mutex() {
        let name = format!("Local\\RTaskMgr-Probe-{}", std::process::id());
        assert!(!is_named_running(&name));
        assert!(claim_named(&name));
        assert!(is_named_running(&name));
    }
}
