#![windows_subsystem = "windows"]
#![allow(unsafe_op_in_unsafe_fn)]
//! Rustdows Shortcuts: one window to view and change the shortcuts of every installed Rustdows tool.
//! Follows the shared Rustdows style and language live; changes are written to %APPDATA%\Rustdows\shortcuts.txt and
//! broadcast (`RustdowsShortcutsChanged`) so every running tool picks them up without a restart.
#[macro_use]
extern crate rustdows_common;

mod paint;
mod state;
mod wndproc;

use paint::{frame, refresh_fonts};
use state::{any_installed, parse_cli_arg, tool_idx, App};
use std::{
    cell::RefCell,
    mem::zeroed,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Graphics::GdiPlus::{GdiplusShutdown, GdiplusStartup, GdiplusStartupInput},
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW},
    UI::{
        HiDpi::{
            GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        },
        WindowsAndMessaging::*,
    },
};
use rustdows_common::shortcuts::{self as sc, Tool, TOOLS};

const CLASS: &str = "RustdowsShortcuts";

thread_local! { pub(crate) static APP: RefCell<App> = RefCell::new(App::default()); }

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn focus_existing(arg: &str) -> bool {
    unsafe {
        let h = FindWindowW(wide(CLASS).as_ptr(), null());
        if h.is_null() {
            return false;
        }
        if !arg.is_empty() {
            let bytes = arg.as_bytes();
            let cds = COPYDATASTRUCT { dwData: 0, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
            SendMessageW(h, WM_COPYDATA, 0, &cds as *const _ as isize);
        }
        ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
        SetForegroundWindow(h);
        true
    }
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    if focus_existing(&arg) {
        return;
    }
    let (init_tool, force_all) = parse_cli_arg(&arg);
    sc::reload();
    let table = sc::snapshot();
    let installed = TOOLS.map(Tool::is_installed);
    let show_all = force_all || !any_installed(&installed) || init_tool.is_some_and(|tl| !installed[tool_idx(tl)]);

    unsafe {
        let (mut token, mut input): (usize, GdiplusStartupInput) = (0, zeroed());
        input.GdiplusVersion = 1;
        GdiplusStartup(&mut token, &input, null_mut());
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
            SetProcessDPIAware();
        }
        let dpi = GetDpiForSystem() as i32;
        APP.with_borrow_mut(|a| {
            a.dpi = dpi;
            a.table = table;
            a.installed = installed;
            a.nav = init_tool;
            a.show_all = show_all;
        });
        refresh_fonts();
        let (inst, cls) = (GetModuleHandleW(null()), wide(CLASS));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc::proc),
            hInstance: inst,
            hIcon: LoadIconW(inst, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: cls.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&wc);
        let title = wide(t!("Горячие клавиши Rustdows", "Rustdows Shortcuts", ja: "Rustdows ショートカット", pt: "Atalhos da Rustdows", zh: "Rustdows 快捷键设置", tw: "Rustdows 快速鍵", uk: "Гарячі клавіші Rustdows"));
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VSCROLL,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            960 * dpi / 96,
            640 * dpi / 96,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        if !hwnd.is_null() {
            let win_dpi = GetDpiForWindow(hwnd) as i32;
            if win_dpi > 0 && win_dpi != dpi {
                APP.with_borrow_mut(|a| a.dpi = win_dpi);
                refresh_fonts();
                SetWindowPos(hwnd, null_mut(), 0, 0, 960 * win_dpi / 96, 640 * win_dpi / 96, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            sc::allow_broadcast(hwnd as _);
            ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, null_mut());
            ChangeWindowMessageFilterEx(hwnd, rustdows_common::style::msg(), MSGFLT_ALLOW, null_mut());
            frame(hwnd);
            let mut wr: windows_sys::Win32::Foundation::RECT = zeroed();
            GetWindowRect(hwnd, &mut wr);
            rustdows_common::win_fx::animate_open(hwnd, wr.left, wr.top, 12, 1);
        }
        let mut m: MSG = zeroed();
        while rustdows_common::msg::next(&mut m) {
            let translate = match m.message {
                WM_KEYDOWN => APP.with_borrow(|a| state::should_translate_key(a, false)),
                WM_SYSKEYDOWN => APP.with_borrow(|a| state::should_translate_key(a, true)),
                _ => true,
            };
            if translate {
                TranslateMessage(&m);
            }
            DispatchMessageW(&m);
        }
        if token != 0 {
            GdiplusShutdown(token);
        }
    }
}
