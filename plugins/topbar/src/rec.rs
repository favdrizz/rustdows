//! Lightweight launcher & IPC client for standalone `rustdows-studio.exe`.
//! Keeps `topbar.exe` free of WGC/D3D11/Media Foundation/WASAPI code while preserving
//! `Win+Shift+R`, `Ctrl+Shift+M`, Quick Settings, Start Menu, `Win+Shift+S` Video,
//! and recording-saved notifications above the dock.

use super::*;
use plan::Rt;

pub(crate) mod ipc;
pub(crate) mod plan;

/// A finished recording: its file path, and why it ended early when nobody stopped it.
pub(crate) type Film = (String, Option<String>);

/// How the last recording ended (populated via `WM_COPYDATA` from `rustdows-studio.exe`, taken by `rec_notice`).
pub(crate) static DONE: Mutex<Option<Result<Film, String>>> = Mutex::new(None);

pub(crate) fn open_studio() {
    unsafe { ipc::spawn_or_focus_studio() };
}

pub(crate) fn running() -> bool {
    ipc::remote_running()
}

pub(crate) fn stop() {
    unsafe { ipc::send_stop_to_host() };
}

/// Toggles microphone mute during an active recording (e.g. `Ctrl+Shift+M`).
pub(crate) fn toggle_mic_mute() {
    unsafe { ipc::send_mic_mute_to_host() };
}

/// Ask an active external recording session to finalize when `topbar` exits.
pub(crate) fn finish() {
    if running() {
        stop();
    }
}

/// Launches a region recording in standalone `rustdows-studio.exe`.
pub(crate) fn start(r: Rt, sound_flag: bool) {
    if running() {
        return;
    }
    unsafe { ipc::spawn_region(r, sound_flag) };
}

pub(crate) fn stop_text() -> &'static str {
    t!("Стоп", "Stop", ja: "停止", pt: "Parar", zh: "停止", cs: "Zastavit", es: "Detener", de: "Stopp", fr: "Arrêter", tr: "Durdur", tw: "停止", ko: "중지", uk: "Стоп")
}
