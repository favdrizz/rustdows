//! Per-application WASAPI process loopback (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`),
//! full-system loopback, optional microphone capture, universal channel/sample-rate adapter
//! (mono mics, stereo, 5.1/7.1 surround headsets, Int16/Int24/Int32/Float32, 44.1–192 kHz),
//! master-clock dual-FIFO synchronizer (`1024`-frame AAC-native blocks, click-free micro-fades,
//! clock-drift guard, default-device hot-swap), DC high-pass filter, hysteresis+hold noise gate,
//! soft limiter, and optional sample-aligned `.mic.wav` stem writer.
//!
//! 100% documented Windows audio APIs — zero DLL injection, zero driver, zero Vanguard conflict.
//! Privacy guarantee: when `mic_enabled == false`, no `eCapture` endpoint is ever opened.

use super::{
    cfg::{AppAudioMode, NoiseGate, RecorderConfig},
    plan::HZ,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::c_void,
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    mem::{size_of, zeroed},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::Audio::*,
        System::{
            Com::{
                BLOB, CLSCTX_ALL, CoCreateInstance, CoTaskMemFree,
                StructuredStorage::PROPVARIANT,
            },
            Variant::VT_BLOB,
        },
        UI::WindowsAndMessaging::{
            GW_OWNER, GetClassNameW, GetWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
            IsIconic, IsWindowVisible,
        },
    },
    core::{GUID, HRESULT, Interface, implement},
};

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// Native Media Foundation AAC-LC frame size (`1024` stereo frames = `21.333 ms` at `48 kHz`).
pub(super) const AAC_BLOCK_FRAMES: usize = 1024;
/// `32 ms` (`1,536` frames) jitter cushion absorbs asynchronous WASAPI hardware interrupts
/// and brief game-loading spikes without ever underrunning.
pub(super) const JITTER_CUSHION_FRAMES: i64 = HZ * 32 / 1000;
/// Smooth click-free fractional drift adaptation bounds:
/// above `85 ms` gently consume `1.0018x`, melting USB crystal drift with zero audible clicks;
/// hard `200 ms` ceiling retains a `128`-frame cosine cross-fade guard for runaway drivers.
const DRIFT_HIGH_FRAMES: usize = (HZ as usize) * 85 / 1000;
const DRIFT_LOW_FRAMES: usize = (HZ as usize) * 14 / 1000;
const MAX_FIFO_FRAMES: usize = (HZ as usize) * 200 / 1000;
const TRIM_TARGET_FRAMES: usize = (HZ as usize) * 45 / 1000;
/// `32` frames (`0.67 ms`) cosine micro-fade prevents clicks when WASAPI loopback pauses/resumes packets.
const MICRO_FADE_FRAMES: usize = 32;
const DRIFT_CROSSFADE_FRAMES: usize = 128;
/// `160 ms` (`7,680` frames) voice hold prevents noise-gate chatter between speech syllables.
const GATE_HOLD_FRAMES: usize = (HZ as usize) * 160 / 1000;
const SQRT_HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct WaveFormatExtensibleRaw {
    fmt: WAVEFORMATEX,
    samples: u16,
    channel_mask: u32,
    sub_format: GUID,
}

/// Live lock-free controls shared between Recorder Studio, floating HUD, and the audio mixer thread.
pub(crate) struct LiveAudioControls {
    pub app_muted: AtomicBool,
    pub mic_muted: AtomicBool,
    pub app_gain_pct: AtomicU32,
    pub mic_gain_pct: AtomicU32,
    /// Peak meter scaled `0..=1000` (divide by 1000.0 for `0.0..=1.0`).
    pub app_peak_vu: AtomicU32,
    pub mic_peak_vu: AtomicU32,
    /// Monotonic generation token so superseded VU probes never clobber a newer probe or active session.
    pub probe_gen: AtomicU64,
}

impl LiveAudioControls {
    pub(crate) fn from_cfg(cfg: &RecorderConfig) -> Self {
        Self {
            app_muted: AtomicBool::new(cfg.app_muted),
            mic_muted: AtomicBool::new(false),
            app_gain_pct: AtomicU32::new(cfg.app_volume_pct.min(150)),
            mic_gain_pct: AtomicU32::new(cfg.mic_volume_pct.min(200)),
            app_peak_vu: AtomicU32::new(0),
            mic_peak_vu: AtomicU32::new(0),
            probe_gen: AtomicU64::new(0),
        }
    }

    /// Advances the probe generation and returns the new token.
    pub(crate) fn begin_probe(&self) -> u64 {
        self.probe_gen.fetch_add(1, Relaxed).wrapping_add(1)
    }

    pub(crate) fn write_probe_vu(&self, generation: u64, app: u32, mic: u32) {
        if self.probe_gen.load(Relaxed) == generation {
            self.app_peak_vu.store(app, Relaxed);
            self.mic_peak_vu.store(mic, Relaxed);
        }
    }

    pub(crate) fn decay_probe_vu(&self, generation: u64, app: Option<u32>, mic: Option<u32>) {
        if self.probe_gen.load(Relaxed) != generation {
            return;
        }
        match app {
            Some(v) => self.app_peak_vu.store(v, Relaxed),
            None => {
                let prev = self.app_peak_vu.load(Relaxed);
                self.app_peak_vu.store(prev.saturating_sub(90), Relaxed);
            }
        }
        match mic {
            Some(v) => self.mic_peak_vu.store(v, Relaxed),
            None => {
                let prev = self.mic_peak_vu.load(Relaxed);
                self.mic_peak_vu.store(prev.saturating_sub(90), Relaxed);
            }
        }
    }

    pub(crate) fn clear_probe_vu(&self, generation: u64) {
        self.write_probe_vu(generation, 0, 0);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AppTarget {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub exe: String,
    pub is_iconic: bool,
    pub is_fullscreen_like: bool,
}

/// Identifies a target game/application across launcher→game process handoffs.
#[derive(Clone, Debug, Default)]
pub(crate) struct AppTargetSpec {
    pub initial_pid: u32,
    #[allow(dead_code)]
    pub target_hwnd: Option<isize>,
    pub exe_stem: String,
    pub exe_path: String,
}

impl AppTargetSpec {
    pub(crate) unsafe fn from_pid_and_hwnd(initial_pid: u32, target_hwnd: Option<isize>) -> Self {
        let mut pid = initial_pid;
        if pid == 0 && let Some(hw) = target_hwnd && hw != 0 {
            GetWindowThreadProcessId(windows::Win32::Foundation::HWND(hw as _), Some(&mut pid));
        }
        let exe_path = exe_path_of_pid(pid);
        let exe_stem = Path::new(&exe_path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self { initial_pid: pid, target_hwnd, exe_stem, exe_path }
    }
}

fn stem_lower(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Matches a newly spawned game/child audio PID when a launcher (`VALORANT.exe`, Riot Client, Steam, Electron)
/// spawns its actual audio-producing process after recording started.
pub(crate) fn match_spawned_game_pid(
    spec: &AppTargetSpec,
    active_sessions: &[(String, u32, String)],
    fg_pid_and_exe: Option<(u32, String, bool)>,
) -> Option<u32> {
    if spec.initial_pid != 0 && active_sessions.iter().any(|(_, pid, _)| *pid == spec.initial_pid) {
        return Some(spec.initial_pid);
    }
    if !spec.exe_stem.is_empty() {
        if let Some((_, spid, _)) = active_sessions.iter().find(|(_, _, spath)| {
            let st = stem_lower(spath);
            same_app_family(&st, spath, &spec.exe_stem, &spec.exe_path)
        }) {
            return Some(*spid);
        }
    }
    if let Some((fg_pid, fg_path, is_fullscreen_like)) = fg_pid_and_exe
        && is_fullscreen_like
        && fg_pid != 0
        && !is_generic_host_stem(&stem_lower(&fg_path))
        && active_sessions.iter().any(|(_, spid, _)| *spid == fg_pid)
    {
        return Some(fg_pid);
    }
    None
}

/// Chooses an optional secondary playback endpoint for Smart Auto multi-output game capture
/// so dual setups (e.g. Realtek speakers + USB gaming headset / HDMI monitor / separate `eCommunications`)
/// capture 100% of game and chat audio. Returns `None` when the user pinned an explicit output device.
pub(super) fn pick_secondary_loopback_id(
    explicit_out_id: &str,
    primary_id: &str,
    comm_default_id: Option<&str>,
    active_session_endpoints: &[String],
) -> Option<String> {
    if !explicit_out_id.is_empty() {
        return None;
    }
    if let Some(id) = active_session_endpoints.iter().find(|id| !id.is_empty() && id.as_str() != primary_id) {
        return Some(id.clone());
    }
    if let Some(cid) = comm_default_id
        && !cid.is_empty()
        && cid != primary_id
    {
        return Some(cid.to_string());
    }
    None
}

/// Lists all currently active (`AudioSessionStateActive`) render sessions across every active playback endpoint.
pub(crate) unsafe fn list_active_audio_sessions() -> Vec<(String, u32, String)> {
    let mut out = Vec::new();
    let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
        return out;
    };
    let Ok(col) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
        return out;
    };
    let count = col.GetCount().unwrap_or(0);
    let my_pid = std::process::id();
    for i in 0..count {
        let Ok(dev) = col.Item(i) else { continue };
        let Some(dev_id) = rustdows_common::audio::dev_id(&dev) else { continue };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
        let Ok(se) = mgr.GetSessionEnumerator() else { continue };
        let sc = se.GetCount().unwrap_or(0);
        for s in 0..sc {
            let Ok(ctrl) = se.GetSession(s) else { continue };
            let Ok(state) = ctrl.GetState() else { continue };
            if state.0 != 1 /* AudioSessionStateActive */ {
                continue;
            }
            let Ok(c2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            let Ok(pid) = c2.GetProcessId() else { continue };
            if pid == 0 || pid == my_pid {
                continue;
            }
            out.push((dev_id.clone(), pid, exe_path_of_pid(pid)));
        }
    }
    out
}

pub(crate) unsafe fn comm_default_render_id() -> Option<String> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let dev = enumerator.GetDefaultAudioEndpoint(eRender, eCommunications).ok()?;
    rustdows_common::audio::dev_id(&dev)
}

pub(crate) unsafe fn foreground_app_audio_hint() -> Option<(u32, String, bool)> {
    let fg = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
    if fg.is_null() {
        return None;
    }
    let mut pid = 0u32;
    windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, &mut pid);
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let mut rc = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut fs_like = false;
    if windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(fg, &mut rc) != 0 {
        let mon = windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(fg, windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST);
        let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO = zeroed();
        mi.cbSize = size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
        if windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi) != 0 {
            let mw = mi.rcMonitor.right - mi.rcMonitor.left;
            let mh = mi.rcMonitor.bottom - mi.rcMonitor.top;
            fs_like = (rc.right - rc.left) >= mw && (rc.bottom - rc.top) >= mh;
        }
    }
    Some((pid, exe_path_of_pid(pid), fs_like))
}

unsafe fn exe_path_of_pid(pid: u32) -> String {
    use windows_sys::Win32::{
        Foundation::CloseHandle as SysCloseHandle,
        System::Threading::{OpenProcess, QueryFullProcessImageNameW},
    };
    if pid == 0 {
        return String::new();
    }
    let p = OpenProcess(0x1000 /* PROCESS_QUERY_LIMITED_INFORMATION */, 0, pid);
    if p.is_null() {
        return String::new();
    }
    let (mut b, mut n) = ([0u16; 520], 520u32);
    let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
    SysCloseHandle(p);
    if ok == 0 { String::new() } else { String::from_utf16_lossy(&b[..n as usize]).to_lowercase() }
}

fn is_generic_host_stem(stem: &str) -> bool {
    matches!(
        stem,
        "" | "explorer" | "cmd" | "powershell" | "pwsh" | "wt" | "conhost" | "svchost"
            | "services" | "wininit" | "winlogon" | "userinit" | "sihost" | "taskhostw"
            | "dllhost" | "rundll32" | "applicationframehost" | "topbar" | "rs-launcher"
            | "rust-explorer" | "rustdows" | "rustdows-studio" | "steam" | "steamwebhelper"
            | "epicgameslauncher" | "riotclientservices" | "riot client"
    )
}

pub(crate) fn same_app_family(child_stem: &str, child_path: &str, parent_stem: &str, parent_path: &str) -> bool {
    if is_generic_host_stem(parent_stem) || is_generic_host_stem(child_stem) {
        return false;
    }
    if child_stem == parent_stem {
        return true;
    }
    if child_stem.len() >= 4 && parent_stem.len() >= 4
        && (child_stem.starts_with(parent_stem) || parent_stem.starts_with(child_stem))
    {
        return true;
    }
    fn dir_of(p: &str) -> &str {
        Path::new(p)
            .parent()
            .and_then(|d| d.to_str())
            .unwrap_or("")
            .trim_end_matches(['\\', '/'])
    }
    let (cd, pd) = (dir_of(child_path), dir_of(parent_path));
    if cd.len() < 12 || pd.len() < 12 || cd.contains(r"\windows\") || pd.contains(r"\windows\") {
        return false;
    }
    cd == pd || cd.starts_with(&format!(r"{pd}\")) || pd.starts_with(&format!(r"{cd}\"))
}

/// Walks up alive parent processes within the same application family so
/// `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE` captures sibling audio subprocesses
/// (Chromium/Electron/Discord `AudioService`, multi-process game wrappers like `VALORANT.exe` -> `Shipping`).
pub(crate) unsafe fn resolve_audio_tree_pid(pid: u32) -> u32 {
    use windows_sys::Win32::{
        Foundation::{CloseHandle as SysCloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        },
    };
    if pid == 0 {
        return 0;
    }
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return pid;
    }
    let mut map: HashMap<u32, (u32, String)> = HashMap::with_capacity(256);
    let mut pe: PROCESSENTRY32W = zeroed();
    pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    if Process32FirstW(snap, &mut pe) != 0 {
        loop {
            let end = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            let exe = String::from_utf16_lossy(&pe.szExeFile[..end]).to_lowercase();
            let stem = Path::new(&exe)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(exe);
            map.insert(pe.th32ProcessID, (pe.th32ParentProcessID, stem));
            if Process32NextW(snap, &mut pe) == 0 {
                break;
            }
        }
    }
    SysCloseHandle(snap);

    let mut cur = pid;
    let mut cur_path = exe_path_of_pid(cur);
    for _ in 0..6 {
        let Some((ppid, cur_stem)) = map.get(&cur).cloned() else { break };
        if ppid <= 4 || ppid == cur {
            break;
        }
        let Some((_, parent_stem)) = map.get(&ppid).cloned() else { break };
        let parent_path = exe_path_of_pid(ppid);
        if same_app_family(&cur_stem, &cur_path, &parent_stem, &parent_path) {
            cur = ppid;
            cur_path = parent_path;
        } else {
            break;
        }
    }
    cur
}

/// Lists visible, non-cloaked top-level application/game windows for window capture and per-app audio isolation.
pub(crate) unsafe fn list_audio_target_apps() -> Vec<AppTarget> {
    struct Ctx {
        out: Vec<AppTarget>,
        seen_pid: HashSet<u32>,
    }
    unsafe extern "system" fn cb(w: windows::Win32::Foundation::HWND, lp: windows::Win32::Foundation::LPARAM) -> windows::core::BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        if !IsWindowVisible(w).as_bool() {
            return true.into();
        }
        if GetWindow(w, GW_OWNER).is_ok_and(|o| !o.0.is_null()) {
            return true.into();
        }
        let mut cloaked = 0u32;
        let _ = windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute(w.0, 14 /* DWMWA_CLOAKED */, &mut cloaked as *mut u32 as *mut c_void, 4);
        if cloaked != 0 {
            return true.into();
        }
        let tlen = GetWindowTextLengthW(w);
        if tlen <= 0 {
            return true.into();
        }
        let mut cls = [0u16; 48];
        let cn = GetClassNameW(w, &mut cls) as usize;
        let cls_s = String::from_utf16_lossy(&cls[..cn]);
        if matches!(
            cls_s.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "topbar" | "topbar_fly" | "RustdowsRec" | "RustdowsRecFrame" | "RustdowsRecStudio" | "RustdowsRecHost" | "RustdowsStudioRegion" | "RustdowsClip"
        ) {
            return true.into();
        }
        let ex = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongW(w.0, windows_sys::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) as u32;
        if (ex & windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW) != 0 {
            return true.into();
        }
        let iconic = IsIconic(w).as_bool();
        let mut fullscreen_like = false;
        if !iconic {
            let mut rc = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(w.0, &mut rc) == 0 || rc.right - rc.left < 160 || rc.bottom - rc.top < 120 {
                return true.into();
            }
            let mon = windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(w.0, windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST);
            let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO = zeroed();
            mi.cbSize = size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
            if windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi) != 0 {
                let (mw, mh) = (mi.rcMonitor.right - mi.rcMonitor.left, mi.rcMonitor.bottom - mi.rcMonitor.top);
                fullscreen_like = (rc.right - rc.left) >= mw && (rc.bottom - rc.top) >= mh;
            }
        } else {
            let mut wp: windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT = zeroed();
            wp.length = size_of::<windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT>() as u32;
            if windows_sys::Win32::UI::WindowsAndMessaging::GetWindowPlacement(w.0, &mut wp) != 0 {
                let nr = wp.rcNormalPosition;
                if nr.right > nr.left && nr.bottom > nr.top && (nr.right - nr.left < 160 || nr.bottom - nr.top < 120) {
                    return true.into();
                }
            }
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut pid));
        if pid == 0 || pid == std::process::id() || !ctx.seen_pid.insert(pid) {
            return true.into();
        }
        let mut title_buf = vec![0u16; tlen as usize + 1];
        let tn = GetWindowTextW(w, &mut title_buf) as usize;
        let title = String::from_utf16_lossy(&title_buf[..tn]).trim().to_string();
        if title.is_empty() || title.starts_with("RzMonitor") || title == "NVIDIA GeForce Overlay" || title == "Windows Input Experience" || title == "SOUI_DUMMY_WND" {
            return true.into();
        }
        let exe = crate::exe_of(w.0);
        let exe_stem = Path::new(&exe)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        ctx.out.push(AppTarget {
            hwnd: w.0 as isize,
            pid,
            title,
            exe: exe_stem,
            is_iconic: iconic,
            is_fullscreen_like: fullscreen_like,
        });
        true.into()
    }
    let mut ctx = Ctx { out: Vec::new(), seen_pid: HashSet::new() };
    let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(Some(cb), windows::Win32::Foundation::LPARAM(&mut ctx as *mut _ as isize));
    ctx.out
}

/// Float32 `n_channels` 48 kHz format descriptor passed to WASAPI.
fn float48_format(channels: u16) -> WAVEFORMATEX {
    let ch = channels.clamp(1, 16);
    let block = ch * 4;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: ch,
        nSamplesPerSec: HZ as u32,
        nAvgBytesPerSec: HZ as u32 * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SampleFmt {
    F32,
    I16,
    I24,
    I32,
}

impl SampleFmt {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 => 2,
        }
    }
}

unsafe fn parse_waveformat(wf: *const WAVEFORMATEX) -> Option<(usize, u32, SampleFmt)> {
    if wf.is_null() {
        return None;
    }
    let tag = (*wf).wFormatTag;
    let ch = (*wf).nChannels as usize;
    let hz = (*wf).nSamplesPerSec;
    let bits = (*wf).wBitsPerSample;
    if !(1..=16).contains(&ch) || !(8_000..=384_000).contains(&hz) {
        return None;
    }
    let is_float = if tag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if tag == WAVE_FORMAT_PCM_TAG {
        false
    } else if tag == WAVE_FORMAT_EXTENSIBLE_TAG && (*wf).cbSize >= 22 {
        let ext = &*(wf as *const WaveFormatExtensibleRaw);
        let sub = ext.sub_format;
        if sub == SUBTYPE_IEEE_FLOAT {
            true
        } else if sub == SUBTYPE_PCM {
            false
        } else {
            return None;
        }
    } else {
        return None;
    };
    let fmt = match (is_float, bits) {
        (true, 32) => SampleFmt::F32,
        (false, 16) => SampleFmt::I16,
        (false, 24) => SampleFmt::I24,
        (false, 32) => SampleFmt::I32,
        _ => return None,
    };
    Some((ch, hz, fmt))
}

#[inline]
fn sanitize_sample(x: f32) -> f32 {
    if x.is_finite() { x.clamp(-4.0, 4.0) } else { 0.0 }
}

/// Converts a single multi-channel frame (`1..=16` channels) to stereo `[L, R]` using
/// centered mono duplication for `1ch` mics and ITU-R BS.775 downmix for `5.1` / `7.1` gaming headsets.
pub(super) fn channels_to_stereo(ch_samples: &[f32]) -> [f32; 2] {
    let s = |i: usize| ch_samples.get(i).copied().map(sanitize_sample).unwrap_or(0.0);
    match ch_samples.len() {
        0 => [0.0, 0.0],
        1 => {
            let m = s(0);
            [m, m]
        }
        2 => [s(0), s(1)],
        3 => {
            let fc = SQRT_HALF * s(2);
            [s(0) + fc, s(1) + fc]
        }
        4 => [s(0) + SQRT_HALF * s(2), s(1) + SQRT_HALF * s(3)],
        5 => {
            let fc = SQRT_HALF * s(2);
            [s(0) + fc + SQRT_HALF * s(3), s(1) + fc + SQRT_HALF * s(4)]
        }
        _ => {
            // 5.1 / 7.1: FL=0, FR=1, FC=2, LFE=3, BL=4, BR=5, (SL=6, SR=7)
            let fc = SQRT_HALF * s(2);
            let mut l = s(0) + fc + SQRT_HALF * s(4);
            let mut r = s(1) + fc + SQRT_HALF * s(5);
            if ch_samples.len() >= 8 {
                l += SQRT_HALF * s(6);
                r += SQRT_HALF * s(7);
            }
            [l, r]
        }
    }
}

fn decode_raw_bytes_to_stereo_frames(raw: &[u8], frames: usize, channels: usize, fmt: SampleFmt, out: &mut Vec<f32>) {
    let bps = fmt.bytes_per_sample();
    let frame_bytes = channels * bps;
    if frame_bytes == 0 || raw.len() < frames * frame_bytes {
        out.resize(out.len() + frames * 2, 0.0);
        return;
    }
    if fmt == SampleFmt::F32 && channels == 2 {
        out.reserve(frames * 2);
        for chunk in raw[..frames * 8].chunks_exact(4) {
            let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            out.push(sanitize_sample(v));
        }
        return;
    }
    let mut ch_buf = [0.0f32; 16];
    let ch_cap = channels.min(16);
    out.reserve(frames * 2);
    for f in 0..frames {
        let base = f * frame_bytes;
        for c in 0..ch_cap {
            let o = base + c * bps;
            ch_buf[c] = match fmt {
                SampleFmt::F32 => f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]),
                SampleFmt::I16 => i16::from_le_bytes([raw[o], raw[o + 1]]) as f32 / 32768.0,
                SampleFmt::I24 => {
                    let v = ((raw[o + 2] as i32) << 24 | (raw[o + 1] as i32) << 16 | (raw[o] as i32) << 8) >> 8;
                    v as f32 / 8_388_608.0
                }
                SampleFmt::I32 => i32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]) as f32 / 2_147_483_648.0,
            };
        }
        let [l, r] = channels_to_stereo(&ch_buf[..ch_cap]);
        out.push(l);
        out.push(r);
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationWaiter {
    hr: Arc<std::sync::atomic::AtomicI32>,
    done: Arc<AtomicBool>,
    wake_event: isize,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationWaiter_Impl {
    fn ActivateCompleted(&self, _op: windows_core::Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        self.hr.store(0, Relaxed);
        self.done.store(true, std::sync::atomic::Ordering::Release);
        if self.wake_event != 0 {
            unsafe { windows_sys::Win32::System::Threading::SetEvent(self.wake_event as windows_sys::Win32::Foundation::HANDLE) };
        }
        Ok(())
    }
}

/// Non-blocking in-flight `ActivateAudioInterfaceAsync` process-loopback activation so the real-time
/// audio thread never blocks for 3 seconds waiting on Windows Audio Engine.
pub(super) struct PendingProcessLoopback {
    op: IActivateAudioInterfaceAsyncOperation,
    done: Arc<AtomicBool>,
    pid: u32,
    started: Instant,
    _prop: PROPVARIANT,
}

impl PendingProcessLoopback {
    pub(super) unsafe fn start(pid: u32, wake_event: isize) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        let params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let sz = size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>();
        let heap_params = windows::Win32::System::Com::CoTaskMemAlloc(sz).cast::<AUDIOCLIENT_ACTIVATION_PARAMS>();
        if heap_params.is_null() {
            return None;
        }
        std::ptr::write(heap_params, params);
        let mut prop: PROPVARIANT = zeroed();
        (*prop.Anonymous.Anonymous).vt = VT_BLOB;
        (*prop.Anonymous.Anonymous).Anonymous.blob = BLOB {
            cbSize: sz as u32,
            pBlobData: heap_params.cast(),
        };
        let hr = Arc::new(std::sync::atomic::AtomicI32::new(-1));
        let done = Arc::new(AtomicBool::new(false));
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationWaiter {
            hr,
            done: done.clone(),
            wake_event,
        }
        .into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&prop), &handler).ok()?;
        Some(Self { op, done, pid, started: Instant::now(), _prop: prop })
    }

    /// Returns `Some(Ok(stream))` when activation completed cleanly, `Some(Err(()))` on failure/timeout,
    /// or `None` while still activating in the background.
    pub(super) unsafe fn poll(&mut self) -> Option<Result<WasapiStream, ()>> {
        if !self.done.load(std::sync::atomic::Ordering::Acquire) {
            if self.started.elapsed() > Duration::from_secs(3) {
                return Some(Err(()));
            }
            return None;
        }
        let mut hr = HRESULT(0);
        let mut unk = None;
        if self.op.GetActivateResult(&mut hr, &mut unk).is_err() || hr.is_err() {
            return Some(Err(()));
        }
        let Some(client) = unk.and_then(|u| u.cast::<IAudioClient>().ok()) else {
            return Some(Err(()));
        };
        WasapiStream::from_client(client, AUDCLNT_STREAMFLAGS_LOOPBACK, false)
            .map(Ok)
            .or(Some(Err(())))
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }
}

struct CoMemGuard(*mut WAVEFORMATEX);
impl Drop for CoMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0.cast())) };
        }
    }
}

pub(super) struct WasapiStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Option<windows_sys::Win32::Foundation::HANDLE>,
    channels: usize,
    src_hz: u32,
    fmt: SampleFmt,
    resample_phase: f64,
    prev_lr: [f32; 2],
    has_prev: bool,
    scratch: Vec<f32>,
}

impl WasapiStream {
    pub(super) fn event_handle(&self) -> Option<windows_sys::Win32::Foundation::HANDLE> {
        self.event
    }

    unsafe fn try_init_with_format(
        client: &IAudioClient,
        base_flags: u32,
        fmt: *const WAVEFORMATEX,
        use_event: bool,
    ) -> Option<Option<windows_sys::Win32::Foundation::HANDLE>> {
        if use_event {
            let ev = windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if !ev.is_null() {
                if client
                    .Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        400_000, // 40 ms shared-mode ring buffer
                        0,
                        fmt,
                        None,
                    )
                    .is_ok()
                    && client.SetEventHandle(windows::Win32::Foundation::HANDLE(ev)).is_ok()
                {
                    return Some(Some(ev));
                }
                windows_sys::Win32::Foundation::CloseHandle(ev);
            }
            return None;
        }
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, base_flags, 5_000_000, 0, fmt, None)
            .ok()
            .map(|()| None)
    }

    unsafe fn from_client(client: IAudioClient, extra_flags: u32, allow_mix_query: bool) -> Option<Self> {
        let auto_flags = extra_flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // 1) Fast path: direct 48 kHz stereo Float32 with event callback (loopback/mic wake instantaneously),
        //    falling back to timer polling on drivers that reject EVENTCALLBACK.
        let fmt2 = float48_format(2);
        for use_ev in [true, false] {
            if let Some(ev) = Self::try_init_with_format(&client, auto_flags, &fmt2, use_ev) {
                if let Ok(capture) = client.GetService::<IAudioCaptureClient>()
                    && client.Start().is_ok()
                {
                    return Some(Self {
                        client,
                        capture,
                        event: ev,
                        channels: 2,
                        src_hz: HZ as u32,
                        fmt: SampleFmt::F32,
                        resample_phase: 0.0,
                        prev_lr: [0.0, 0.0],
                        has_prev: false,
                        scratch: Vec::new(),
                    });
                }
                if let Some(h) = ev {
                    windows_sys::Win32::Foundation::CloseHandle(h);
                }
                return None;
            }
        }
        if !allow_mix_query {
            return None;
        }
        // 2) Device native channel count (1ch mono mic, 6ch/8ch 5.1/7.1 surround headset) converted to 48 kHz Float32 by WASAPI.
        let mix_ptr = client.GetMixFormat().ok()?;
        let _guard = CoMemGuard(mix_ptr);
        let native_ch = (*mix_ptr).nChannels.clamp(1, 16);
        let fmt_n = float48_format(native_ch);
        for use_ev in [true, false] {
            if let Some(ev) = Self::try_init_with_format(&client, auto_flags, &fmt_n, use_ev) {
                if let Ok(capture) = client.GetService::<IAudioCaptureClient>()
                    && client.Start().is_ok()
                {
                    return Some(Self {
                        client,
                        capture,
                        event: ev,
                        channels: native_ch as usize,
                        src_hz: HZ as u32,
                        fmt: SampleFmt::F32,
                        resample_phase: 0.0,
                        prev_lr: [0.0, 0.0],
                        has_prev: false,
                        scratch: Vec::new(),
                    });
                }
                if let Some(h) = ev {
                    windows_sys::Win32::Foundation::CloseHandle(h);
                }
                return None;
            }
        }
        // 3) Raw device mix format fallback with in-engine decoding & resampling.
        let (channels, src_hz, fmt) = parse_waveformat(mix_ptr)?;
        let ev = Self::try_init_with_format(&client, extra_flags, mix_ptr, true)
            .or_else(|| Self::try_init_with_format(&client, extra_flags, mix_ptr, false))?;
        let Ok(capture) = client.GetService::<IAudioCaptureClient>() else {
            if let Some(h) = ev {
                windows_sys::Win32::Foundation::CloseHandle(h);
            }
            return None;
        };
        if client.Start().is_err() {
            if let Some(h) = ev {
                windows_sys::Win32::Foundation::CloseHandle(h);
            }
            return None;
        }
        Some(Self {
            client,
            capture,
            event: ev,
            channels,
            src_hz,
            fmt,
            resample_phase: 0.0,
            prev_lr: [0.0, 0.0],
            has_prev: false,
            scratch: Vec::with_capacity(4096),
        })
    }

    /// Opens per-application process loopback including all child audio subprocesses of `pid`.
    pub(super) unsafe fn open_process_loopback(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        let tree_pid = resolve_audio_tree_pid(pid);
        Self::open_process_loopback_exact(tree_pid).or_else(|| {
            if tree_pid != pid {
                Self::open_process_loopback_exact(pid)
            } else {
                None
            }
        })
    }

    unsafe fn open_process_loopback_exact(pid: u32) -> Option<Self> {
        let mut pending = PendingProcessLoopback::start(pid, 0)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(res) = pending.poll() {
                return res.ok();
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        None
    }

    pub(super) unsafe fn open_render_loopback_by_id(device_id: &str) -> Option<(Self, String)> {
        let dev = if device_id.is_empty() {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?
        } else {
            rustdows_common::audio::device_by_id(device_id)?
        };
        let id = rustdows_common::audio::dev_id(&dev).unwrap_or_default();
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let stream = Self::from_client(client, AUDCLNT_STREAMFLAGS_LOOPBACK, true)?;
        Some((stream, id))
    }

    pub(super) unsafe fn open_mic(device_id: &str) -> Option<(Self, String)> {
        let dev = rustdows_common::audio::device_by_id(device_id)
            .or_else(|| rustdows_common::audio::default_device(true))?;
        let id = rustdows_common::audio::dev_id(&dev).unwrap_or_default();
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let stream = Self::from_client(client, 0, true)?;
        Some((stream, id))
    }

    /// Reads all queued packets and converts them to 48 kHz stereo Float32 samples into `out`.
    /// Returns `false` if the underlying endpoint invalidated or disconnected.
    pub(super) unsafe fn read_f32(&mut self, out: &mut Vec<f32>) -> bool {
        let direct_48k = self.src_hz == HZ as u32;
        if !direct_48k {
            self.scratch.clear();
        }
        loop {
            let Ok(waiting) = self.capture.GetNextPacketSize() else { return false };
            if waiting == 0 {
                break;
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            if self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                return false;
            }
            let n_frames = frames as usize;
            let dst = if direct_48k { &mut *out } else { &mut self.scratch };
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                dst.resize(dst.len() + n_frames * 2, 0.0);
            } else {
                let byte_len = n_frames * self.channels * self.fmt.bytes_per_sample();
                let raw = std::slice::from_raw_parts(data.cast::<u8>(), byte_len);
                decode_raw_bytes_to_stereo_frames(raw, n_frames, self.channels, self.fmt, dst);
            }
            if self.capture.ReleaseBuffer(frames).is_err() {
                return false;
            }
        }
        if !direct_48k && !self.scratch.is_empty() {
            self.resample_scratch_into(out);
        }
        true
    }

    fn resample_scratch_into(&mut self, out: &mut Vec<f32>) {
        let in_frames = self.scratch.len() / 2;
        if in_frames == 0 {
            return;
        }
        if !self.has_prev {
            self.prev_lr = [self.scratch[0], self.scratch[1]];
            self.has_prev = true;
        }
        let step = self.src_hz as f64 / HZ as f64;
        // `resample_phase` in `[0.0, in_frames)`: 0.0 interpolates between `prev_lr` (index -1) and frame 0.
        let mut pos = self.resample_phase;
        while pos < in_frames as f64 {
            let idx = pos.floor() as isize;
            let frac = (pos - idx as f64) as f32;
            let (a, b) = if idx <= 0 {
                let cur = [self.scratch[0], self.scratch[1]];
                if idx < 0 { (self.prev_lr, cur) } else if in_frames > 1 { (cur, [self.scratch[2], self.scratch[3]]) } else { (cur, cur) }
            } else {
                let i0 = (idx as usize).min(in_frames - 1);
                let i1 = (i0 + 1).min(in_frames - 1);
                ([self.scratch[i0 * 2], self.scratch[i0 * 2 + 1]], [self.scratch[i1 * 2], self.scratch[i1 * 2 + 1]])
            };
            out.push(a[0] + (b[0] - a[0]) * frac);
            out.push(a[1] + (b[1] - a[1]) * frac);
            pos += step;
        }
        self.resample_phase = pos - in_frames as f64;
        self.prev_lr = [self.scratch[(in_frames - 1) * 2], self.scratch[(in_frames - 1) * 2 + 1]];
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
        if let Some(ev) = self.event.take() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(ev) };
        }
    }
}

/// First-order `~20 Hz` DC-blocking high-pass filter for microphone capture (removes sub-bass rumble & DC offset clicks).
#[derive(Default, Clone, Copy)]
pub(super) struct DcBlocker {
    prev_in: [f32; 2],
    prev_out: [f32; 2],
}

impl DcBlocker {
    pub(super) fn process_stereo(&mut self, buf: &mut [f32]) {
        const R: f32 = 0.9974; // ~20 Hz pole at 48 kHz
        for pair in buf.chunks_exact_mut(2) {
            for ch in 0..2 {
                let x = sanitize_sample(pair[ch]);
                let y = x - self.prev_in[ch] + R * self.prev_out[ch];
                self.prev_in[ch] = x;
                self.prev_out[ch] = if y.abs() < 1e-20 { 0.0 } else { y };
                pair[ch] = self.prev_out[ch];
            }
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Per-source stereo sample FIFO synchronized to the recording master clock:
/// - Wall-clock anchored silence pre-padding prevents fake underruns when WASAPI loopback pauses during game silence.
/// - Smooth fractional drift adaptation (`1.0018x` above `85 ms`) eliminates USB crystal skew with zero clicks.
/// - Cosine micro-fades (`0.67 ms`) prevent pops at genuine stream boundaries.
pub(super) struct SourceFifo {
    q: VecDeque<f32>,
    was_underrun: bool,
    last_lr: [f32; 2],
    read_frac: f64,
}

impl SourceFifo {
    pub(super) fn new() -> Self {
        Self {
            q: VecDeque::with_capacity(MAX_FIFO_FRAMES * 2 + 2048),
            was_underrun: true,
            last_lr: [0.0, 0.0],
            read_frac: 0.0,
        }
    }

    pub(super) fn frames(&self) -> usize {
        self.q.len() / 2
    }

    pub(super) fn clear(&mut self) {
        self.q.clear();
        self.was_underrun = true;
        self.last_lr = [0.0, 0.0];
        self.read_frac = 0.0;
    }

    /// Anchors incoming WASAPI loopback audio after an idle silence interval (`GetNextPacketSize == 0`)
    /// so the attack lands at its exact wall-clock position and immediately restores the jitter cushion.
    pub(super) fn push_loopback_anchored(&mut self, samples: &[f32], target_buffered_frames: usize) {
        let new_frames = samples.len() / 2;
        if new_frames == 0 {
            return;
        }
        if self.was_underrun && self.frames() == 0 {
            let cap = (JITTER_CUSHION_FRAMES as usize) + AAC_BLOCK_FRAMES;
            let pad_frames = target_buffered_frames.saturating_sub(new_frames).min(cap);
            if pad_frames > 0 {
                self.q.reserve(pad_frames * 2 + new_frames * 2);
                for _ in 0..pad_frames * 2 {
                    self.q.push_back(0.0);
                }
            }
        }
        self.push_stereo(samples);
    }

    pub(super) fn push_stereo(&mut self, samples: &[f32]) {
        let even_len = samples.len() & !1;
        if even_len == 0 {
            return;
        }
        self.q.reserve(even_len);
        for &s in &samples[..even_len] {
            self.q.push_back(sanitize_sample(s));
        }
        // Hard safety ceiling (200 ms): cross-fade trim down to 45 ms only if a driver dumps a runaway burst.
        if self.frames() > MAX_FIFO_FRAMES {
            let drop_frames = self.frames().saturating_sub(TRIM_TARGET_FRAMES);
            let xf = DRIFT_CROSSFADE_FRAMES.min(drop_frames).min(TRIM_TARGET_FRAMES);
            let mut tail = Vec::with_capacity(xf * 2);
            for i in 0..xf * 2 {
                tail.push(self.q[i]);
            }
            drop(self.q.drain(..drop_frames * 2));
            for i in 0..xf {
                let t = (i as f32 + 0.5) / xf as f32;
                let l_new = self.q[i * 2];
                let r_new = self.q[i * 2 + 1];
                self.q[i * 2] = tail[i * 2] * (1.0 - t) + l_new * t;
                self.q[i * 2 + 1] = tail[i * 2 + 1] * (1.0 - t) + r_new * t;
            }
            self.read_frac = 0.0;
        }
    }

    pub(super) fn pull_frames(&mut self, n_frames: usize, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(n_frames * 2);
        let cur_frames = self.frames();
        let step = if !self.was_underrun && cur_frames > DRIFT_HIGH_FRAMES {
            1.0018
        } else if !self.was_underrun && cur_frames > 240 && cur_frames < DRIFT_LOW_FRAMES {
            0.9992
        } else {
            1.0
        };

        let mut avail = 0usize;
        if step == 1.0 && self.read_frac == 0.0 {
            avail = cur_frames.min(n_frames);
            for _ in 0..avail * 2 {
                out.push(self.q.pop_front().unwrap_or(0.0));
            }
        } else {
            for _ in 0..n_frames {
                if self.frames() < 2 {
                    if self.frames() == 1 && avail < n_frames {
                        out.push(self.q.pop_front().unwrap_or(0.0));
                        out.push(self.q.pop_front().unwrap_or(0.0));
                        avail += 1;
                    }
                    self.read_frac = 0.0;
                    break;
                }
                let f = self.read_frac as f32;
                let l = self.q[0] + (self.q[2] - self.q[0]) * f;
                let r = self.q[1] + (self.q[3] - self.q[1]) * f;
                out.push(l);
                out.push(r);
                avail += 1;
                self.read_frac += step;
                let adv = self.read_frac.floor() as usize;
                if adv > 0 {
                    self.read_frac -= adv as f64;
                    let drop_n = adv.min(self.frames());
                    for _ in 0..drop_n * 2 {
                        let _ = self.q.pop_front();
                    }
                }
            }
            if step == 1.0 && self.read_frac < 0.01 {
                self.read_frac = 0.0;
            }
        }
        if avail > 0 {
            if self.was_underrun {
                let fade_n = MICRO_FADE_FRAMES.min(avail);
                for i in 0..fade_n {
                    let g = 0.5 * (1.0 - (std::f32::consts::PI * (i as f32 + 0.5) / fade_n as f32).cos());
                    out[i * 2] *= g;
                    out[i * 2 + 1] *= g;
                }
            }
            self.last_lr = [out[avail * 2 - 2], out[avail * 2 - 1]];
        }
        if avail < n_frames {
            let missing = n_frames - avail;
            let fade_n = MICRO_FADE_FRAMES.min(missing);
            let [ll, lr] = self.last_lr;
            if ll.abs() > 1e-6 || lr.abs() > 1e-6 {
                for i in 0..fade_n {
                    let g = 0.5 * (1.0 + (std::f32::consts::PI * (i as f32 + 1.0) / fade_n as f32).cos());
                    out.push(ll * g);
                    out.push(lr * g);
                }
                out.resize(n_frames * 2, 0.0);
            } else {
                out.resize(n_frames * 2, 0.0);
            }
            self.last_lr = [0.0, 0.0];
            self.was_underrun = true;
            self.read_frac = 0.0;
        } else {
            self.was_underrun = false;
        }
    }
}

/// Smooth knee soft-limiter mapping Float32 into `[-1.0, 1.0]` without harsh digital clipping.
pub(super) fn soft_clip(x: f32) -> f32 {
    let x = sanitize_sample(x);
    if x.abs() <= 0.85 {
        x
    } else {
        x.signum() * (0.85 + 0.15 * ((x.abs() - 0.85) / 0.15).tanh())
    }
}

/// Broadcast noise gate state with dual-threshold hysteresis and `160 ms` voice hold time.
#[derive(Clone, Copy)]
pub(super) struct GateState {
    pub env: f32,
    pub hold_frames: usize,
}

impl Default for GateState {
    fn default() -> Self {
        Self { env: 1.0, hold_frames: 0 }
    }
}

/// Applies noise gate hysteresis + hold to a stereo mic buffer, returning raw peak amplitude (`0.0..=1.5`).
pub(super) fn apply_noise_gate(buf: &mut [f32], gate: NoiseGate, state: &mut GateState) -> f32 {
    let open_thresh = gate.threshold();
    let close_thresh = open_thresh * 0.65;
    let mut peak = 0.0f32;
    for pair in buf.chunks_exact_mut(2) {
        let l = sanitize_sample(pair[0]);
        let r = sanitize_sample(pair[1]);
        let lvl = l.abs().max(r.abs());
        if lvl > peak {
            peak = lvl;
        }
        if open_thresh > 0.0 {
            let target = if lvl >= open_thresh {
                state.hold_frames = GATE_HOLD_FRAMES;
                1.0
            } else if state.hold_frames > 0 && lvl >= close_thresh {
                state.hold_frames -= 1;
                1.0
            } else if state.hold_frames > 0 {
                state.hold_frames -= 1;
                1.0
            } else {
                0.0
            };
            // Fast ~1.5 ms attack (0.045), smooth ~75 ms release (0.00065) — zero syllable chatter.
            let coef = if target > state.env { 0.045 } else { 0.00065 };
            state.env += (target - state.env) * coef;
            pair[0] = l * state.env;
            pair[1] = r * state.env;
        } else {
            pair[0] = l;
            pair[1] = r;
        }
    }
    peak.clamp(0.0, 1.5)
}

/// Mixes aligned stereo Float32 `app` + optional `aux_app` + `mic` blocks into interleaved 16-bit PCM bytes (`out_pcm`).
/// When `separate_mic` is provided, writes gained/gated microphone PCM16 bytes there too.
/// Returns `(app_peak, mic_peak)` in `0.0..=1.0`.
#[allow(clippy::too_many_arguments)]
pub(super) fn mix_to_pcm16_with_aux(
    app: &[f32],
    aux_app: &[f32],
    mic: &mut [f32],
    app_gain: f32,
    mic_gain: f32,
    mic_muted: bool,
    gate: NoiseGate,
    gate_state: &mut GateState,
    out_pcm: &mut Vec<u8>,
    mut separate_mic: Option<&mut Vec<u8>>,
) -> (f32, f32) {
    let raw_mic_peak = apply_noise_gate(mic, gate, gate_state);
    let eff_mic_gain = if mic_muted { 0.0 } else { mic_gain };
    let frames = (app.len() / 2).max(aux_app.len() / 2).max(mic.len() / 2);
    out_pcm.reserve(frames * 4);
    if let Some(sep) = separate_mic.as_deref_mut() {
        sep.reserve(frames * 4);
    }
    let mut app_peak = 0.0f32;
    let mut mic_peak = 0.0f32;
    for i in 0..frames * 2 {
        let a_pri = sanitize_sample(app.get(i).copied().unwrap_or(0.0));
        let a_aux = sanitize_sample(aux_app.get(i).copied().unwrap_or(0.0));
        let a = (a_pri + a_aux) * app_gain;
        let m = sanitize_sample(mic.get(i).copied().unwrap_or(0.0)) * eff_mic_gain;
        app_peak = app_peak.max(a.abs());
        mic_peak = mic_peak.max(m.abs());
        let mixed = (soft_clip(a + m) * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        out_pcm.extend_from_slice(&mixed.to_le_bytes());
        if let Some(sep) = separate_mic.as_deref_mut() {
            let ms = (soft_clip(m) * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            sep.extend_from_slice(&ms.to_le_bytes());
        }
    }
    if mic_muted {
        mic_peak = 0.0;
    } else if mic_peak == 0.0 && raw_mic_peak > 0.0 && eff_mic_gain > 0.0 {
        mic_peak = (raw_mic_peak * eff_mic_gain).min(1.0);
    }
    (app_peak.min(1.0), mic_peak.min(1.0))
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(super) fn mix_to_pcm16(
    app: &[f32],
    mic: &mut [f32],
    app_gain: f32,
    mic_gain: f32,
    mic_muted: bool,
    gate: NoiseGate,
    gate_state: &mut GateState,
    out_pcm: &mut Vec<u8>,
    separate_mic: Option<&mut Vec<u8>>,
) -> (f32, f32) {
    mix_to_pcm16_with_aux(app, &[], mic, app_gain, mic_gain, mic_muted, gate, gate_state, out_pcm, separate_mic)
}

pub(super) struct WavWriter {
    f: BufWriter<File>,
    data_bytes: u32,
}

impl WavWriter {
    pub(super) fn create(path: &Path) -> Option<Self> {
        let mut f = BufWriter::new(File::create(path).ok()?);
        f.write_all(&[0u8; 44]).ok()?;
        Some(Self { f, data_bytes: 0 })
    }

    pub(super) fn write_pcm(&mut self, pcm: &[u8]) {
        if self.f.write_all(pcm).is_ok() {
            self.data_bytes = self.data_bytes.saturating_add(pcm.len() as u32);
        }
    }

    pub(super) fn finish(mut self) {
        let byte_rate = (HZ * 4) as u32;
        let _ = self.f.seek(SeekFrom::Start(0));
        let _ = self.f.write_all(b"RIFF");
        let _ = self.f.write_all(&(36u32.saturating_add(self.data_bytes)).to_le_bytes());
        let _ = self.f.write_all(b"WAVEfmt ");
        let _ = self.f.write_all(&16u32.to_le_bytes());
        let _ = self.f.write_all(&1u16.to_le_bytes()); // PCM
        let _ = self.f.write_all(&2u16.to_le_bytes()); // stereo
        let _ = self.f.write_all(&(HZ as u32).to_le_bytes());
        let _ = self.f.write_all(&byte_rate.to_le_bytes());
        let _ = self.f.write_all(&4u16.to_le_bytes()); // block align
        let _ = self.f.write_all(&16u16.to_le_bytes()); // bits
        let _ = self.f.write_all(b"data");
        let _ = self.f.write_all(&self.data_bytes.to_le_bytes());
        let _ = self.f.flush();
    }
}

/// Core deterministic master-clock block scheduler (pure & unit-testable without hardware WASAPI handles).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_clocked_blocks(
    app_fifo: &mut SourceFifo,
    mic_fifo: &mut SourceFifo,
    use_app: bool,
    use_mic: bool,
    now_100ns: i64,
    final_flush: bool,
    app_gain: f32,
    mic_gain: f32,
    mic_muted: bool,
    gate: NoiseGate,
    gate_state: &mut GateState,
    app_block: &mut Vec<f32>,
    mic_block: &mut Vec<f32>,
    sep_buf: &mut Vec<u8>,
    mut wav: Option<&mut WavWriter>,
    live: Option<&LiveAudioControls>,
    written: &mut i64,
    send_block: &mut dyn FnMut(Vec<u8>, i64) -> bool,
) -> bool {
    let clock_frames = ((now_100ns.max(0) as i128 * HZ as i128) / 10_000_000) as i64;
    let safe_target = if final_flush {
        clock_frames.max(*written)
    } else {
        (clock_frames - JITTER_CUSHION_FRAMES).max(*written)
    };
    while (safe_target - *written) >= AAC_BLOCK_FRAMES as i64 || (final_flush && safe_target > *written) {
        let rem = (safe_target - *written) as usize;
        let block_frames = if final_flush && rem < AAC_BLOCK_FRAMES { rem } else { AAC_BLOCK_FRAMES };
        if use_app {
            app_fifo.pull_frames(block_frames, app_block);
        } else {
            app_block.clear();
            app_block.resize(block_frames * 2, 0.0);
        }
        if use_mic {
            mic_fifo.pull_frames(block_frames, mic_block);
        } else {
            mic_block.clear();
            mic_block.resize(block_frames * 2, 0.0);
        }
        sep_buf.clear();
        let mut out_pcm = Vec::with_capacity(block_frames * 4);
        let sep_opt = wav.is_some().then_some(&mut *sep_buf);
        let (ap, mp) = mix_to_pcm16(
            app_block,
            mic_block,
            app_gain,
            mic_gain,
            mic_muted,
            gate,
            gate_state,
            &mut out_pcm,
            sep_opt,
        );
        if let Some(l) = live {
            let ap_vu = (ap * 1000.0).round() as u32;
            let mp_vu = (mp * 1000.0).round() as u32;
            let prev_a = l.app_peak_vu.load(Relaxed);
            let prev_m = l.mic_peak_vu.load(Relaxed);
            l.app_peak_vu.store(ap_vu.max(prev_a.saturating_sub(65)), Relaxed);
            l.mic_peak_vu.store(mp_vu.max(prev_m.saturating_sub(65)), Relaxed);
        }
        if let Some(w) = wav.as_deref_mut() && !sep_buf.is_empty() {
            w.write_pcm(sep_buf);
        }
        let from = *written;
        if !send_block(out_pcm, from) {
            return false;
        }
        *written += block_frames as i64;
    }
    true
}

/// Lightweight background probe powering live VU meters inside Recorder Studio when NOT recording.
pub(crate) unsafe fn probe_vu_tick(
    app_mode: AppAudioMode,
    target_pid: u32,
    output_device_id: &str,
    mic_enabled: bool,
    mic_id: &str,
    live: &LiveAudioControls,
    stop: &AtomicBool,
    my_gen: u64,
) {
    let _com = crate::ComGuard::mta();
    let mut app_s = if stop.load(Relaxed) {
        None
    } else {
        match app_mode {
            AppAudioMode::TargetAppOnly => {
                if target_pid != 0 {
                    WasapiStream::open_process_loopback(target_pid)
                } else {
                    WasapiStream::open_render_loopback_by_id(output_device_id).map(|(s, _)| s)
                }
            }
            AppAudioMode::FullSystem => WasapiStream::open_render_loopback_by_id(output_device_id).map(|(s, _)| s),
            AppAudioMode::Muted => None,
        }
    };
    let mut mic_s = if !stop.load(Relaxed) && mic_enabled {
        WasapiStream::open_mic(mic_id).map(|(s, _)| s)
    } else {
        None
    };
    let (mut ab, mut mb) = (Vec::with_capacity(4096), Vec::with_capacity(4096));
    let mut dc = DcBlocker::default();
    while !stop.load(Relaxed) && live.probe_gen.load(Relaxed) == my_gen {
        ab.clear();
        mb.clear();
        if let Some(s) = app_s.as_mut() && !s.read_f32(&mut ab) {
            app_s = None;
        }
        if let Some(s) = mic_s.as_mut() && !s.read_f32(&mut mb) {
            mic_s = None;
        }
        if !mb.is_empty() {
            dc.process_stereo(&mut mb);
        }
        let ag = if live.app_muted.load(Relaxed) { 0.0 } else { live.app_gain_pct.load(Relaxed) as f32 / 100.0 };
        let mg = live.mic_gain_pct.load(Relaxed) as f32 / 100.0;
        let ap = ab.iter().fold(0.0f32, |m, &x| m.max(x.abs())) * ag;
        let mp = mb.iter().fold(0.0f32, |m, &x| m.max(x.abs())) * mg;
        let app_val = (!ab.is_empty()).then(|| (ap.min(1.0) * 1000.0).round() as u32);
        let mic_val = (mic_enabled && !mb.is_empty()).then(|| (mp.min(1.0) * 1000.0).round() as u32);
        live.decay_probe_vu(my_gen, app_val, mic_val);
        std::thread::sleep(Duration::from_millis(33));
    }
    live.clear_probe_vu(my_gen);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_applies_gains_mute_nan_safety_and_soft_limits() {
        let app = vec![0.5f32, 0.5, 1.0, -1.0, f32::NAN, f32::INFINITY];
        let mut mic = vec![0.4f32, 0.4, 0.8, -0.8, f32::NEG_INFINITY, 0.0];
        let mut out = Vec::new();
        let mut sep = Vec::new();
        let mut gs = GateState::default();
        let (ap, mp) = mix_to_pcm16(&app, &mut mic, 1.0, 1.5, false, NoiseGate::Off, &mut gs, &mut out, Some(&mut sep));
        assert_eq!(out.len(), 12);
        assert_eq!(sep.len(), 12);
        assert!(ap > 0.9 && mp > 0.9);
        let s2 = i16::from_le_bytes([out[4], out[5]]);
        let s3 = i16::from_le_bytes([out[6], out[7]]);
        assert!(s2 > 31_000);
        assert!(s3 < -31_000);
        // NaN/Inf sanitized to finite bounded output instead of poisoning peak meters.
        let s4 = i16::from_le_bytes([out[8], out[9]]);
        assert_eq!(s4, 0);

        out.clear();
        sep.clear();
        let (_, mp_muted) = mix_to_pcm16(&[0.0, 0.0], &mut [0.5, 0.5], 1.0, 1.0, true, NoiseGate::Off, &mut gs, &mut out, Some(&mut sep));
        assert_eq!(mp_muted, 0.0);
        assert_eq!(out, vec![0, 0, 0, 0]);
        assert_eq!(sep, vec![0, 0, 0, 0]);
    }

    #[test]
    fn dual_source_async_180hz_pump_matches_wall_clock_with_zero_chops() {
        // Reproduces the exact live failure mode from `Recording 2026-12-28 14-12-45.mp4`:
        // capture loop ticks at 180 Hz (every ~5.55 ms), while WASAPI app loopback and mic capture
        // deliver 10 ms (480-frame) bursts on out-of-phase ticks!
        let mut app_fifo = SourceFifo::new();
        let mut mic_fifo = SourceFifo::new();
        let mut gs = GateState::default();
        let mut app_block = Vec::new();
        let mut mic_block = Vec::new();
        let mut sep_buf = Vec::new();
        let mut written = 0i64;
        let mut all_pcm: Vec<i16> = Vec::new();

        let mut app_phase = 0usize;
        let mut mic_phase = 0usize;
        let mut next_app_100ns = 0i64;
        let mut next_mic_100ns = 50_000i64; // 5.0 ms offset between app and mic hardware interrupts!

        // Run for 2.000 seconds at 180 Hz (360 ticks).
        let total_ticks = 360i64;
        for tick in 1..=total_ticks {
            let now_100ns = tick * 10_000_000 / 180;
            while next_app_100ns <= now_100ns {
                let mut pkt = Vec::with_capacity(480 * 2);
                for _ in 0..480 {
                    let s = 0.45 * (2.0 * std::f32::consts::PI * 440.0 * app_phase as f32 / 48_000.0).sin();
                    pkt.push(s);
                    pkt.push(s);
                    app_phase += 1;
                }
                app_fifo.push_stereo(&pkt);
                next_app_100ns += 100_000; // 10 ms
            }
            while next_mic_100ns <= now_100ns {
                let mut pkt = Vec::with_capacity(480 * 2);
                for _ in 0..480 {
                    let s = 0.35 * (2.0 * std::f32::consts::PI * 700.0 * mic_phase as f32 / 48_000.0).sin();
                    pkt.push(s);
                    pkt.push(s);
                    mic_phase += 1;
                }
                mic_fifo.push_stereo(&pkt);
                next_mic_100ns += 100_000; // 10 ms
            }
            assert!(emit_clocked_blocks(
                &mut app_fifo,
                &mut mic_fifo,
                true,
                true,
                now_100ns,
                false,
                1.0,
                1.0,
                false,
                NoiseGate::Off,
                &mut gs,
                &mut app_block,
                &mut mic_block,
                &mut sep_buf,
                None,
                None,
                &mut written,
                &mut |pcm, _from| {
                    for ch in pcm.chunks_exact(2) {
                        all_pcm.push(i16::from_le_bytes([ch[0], ch[1]]));
                    }
                    true
                },
            ));
        }
        // Final flush on Stop at exact t = 2.000 s.
        assert!(emit_clocked_blocks(
            &mut app_fifo,
            &mut mic_fifo,
            true,
            true,
            20_000_000,
            true,
            1.0,
            1.0,
            false,
            NoiseGate::Off,
            &mut gs,
            &mut app_block,
            &mut mic_block,
            &mut sep_buf,
            None,
            None,
            &mut written,
            &mut |pcm, _from| {
                for ch in pcm.chunks_exact(2) {
                    all_pcm.push(i16::from_le_bytes([ch[0], ch[1]]));
                }
                true
            },
        ));

        // 1) Exact 2.000 s duration (96,000 stereo frames = 192,000 i16 samples) — zero 1.73x stretching!
        assert_eq!(written, 96_000);
        assert_eq!(all_pcm.len(), 96_000 * 2);

        // 2) Zero silent 10 ms chop gaps across the entire steady-state waveform (skip first/last 25 ms cushion).
        for win_idx in 3..195 {
            let slice = &all_pcm[win_idx * 960..(win_idx + 1) * 960];
            let peak = slice.iter().map(|&v| (v as i32).abs()).max().unwrap_or(0);
            assert!(peak > 8_000, "unexpected silent chop hole at 10ms window {win_idx}: peak={peak}");
        }
    }

    #[test]
    fn idle_loopback_does_not_stall_or_click_active_mic() {
        let mut app_fifo = SourceFifo::new();
        let mut mic_fifo = SourceFifo::new();
        let mut gs = GateState::default();
        let (mut ab, mut mb, mut sb) = (Vec::new(), Vec::new(), Vec::new());
        let mut written = 0i64;
        let mut all_pcm: Vec<i16> = Vec::new();

        // 1.0 s total: mic emits continuous 600 Hz sine; app emits 300 Hz for first 0.3s, then STOPS packets (WASAPI idle).
        for ms10 in 0..100i64 {
            let now_100ns = (ms10 + 1) * 100_000;
            if ms10 < 30 {
                let mut pkt = Vec::with_capacity(960);
                for k in 0..480 {
                    let t = (ms10 as usize * 480 + k) as f32 / 48_000.0;
                    let s = 0.4 * (2.0 * std::f32::consts::PI * 300.0 * t).sin();
                    pkt.extend_from_slice(&[s, s]);
                }
                app_fifo.push_stereo(&pkt);
            }
            let mut mpkt = Vec::with_capacity(960);
            for k in 0..480 {
                let t = (ms10 as usize * 480 + k) as f32 / 48_000.0;
                let s = 0.35 * (2.0 * std::f32::consts::PI * 600.0 * t).sin();
                mpkt.extend_from_slice(&[s, s]);
            }
            mic_fifo.push_stereo(&mpkt);
            emit_clocked_blocks(
                &mut app_fifo,
                &mut mic_fifo,
                true,
                true,
                now_100ns,
                ms10 == 99,
                1.0,
                1.0,
                false,
                NoiseGate::Off,
                &mut gs,
                &mut ab,
                &mut mb,
                &mut sb,
                None,
                None,
                &mut written,
                &mut |pcm, _| {
                    for ch in pcm.chunks_exact(2) {
                        all_pcm.push(i16::from_le_bytes([ch[0], ch[1]]));
                    }
                    true
                },
            );
        }
        assert_eq!(written, 48_000);
        // Every 10 ms window after app stops (windows 35..95) still carries full uninterrupted mic voice!
        for w in 35..95 {
            let peak = all_pcm[w * 960..(w + 1) * 960].iter().map(|&v| (v as i32).abs()).max().unwrap_or(0);
            assert!(peak > 9_000, "mic dropped out at 10ms window {w} while app loopback was idle: peak={peak}");
        }
    }

    #[test]
    fn mono_and_7_1_surround_convert_cleanly_to_stereo() {
        // 1-channel mono mic -> centered stereo in both ears
        assert_eq!(channels_to_stereo(&[0.62]), [0.62, 0.62]);
        // 8-channel 7.1 gaming headset -> center dialogue + surround folded cleanly into L/R
        let out = channels_to_stereo(&[0.2, 0.1, 0.5, 0.9 /* LFE ignored */, 0.2, 0.0, 0.0, 0.4]);
        assert!((out[0] - (0.2 + 0.5 * SQRT_HALF + 0.2 * SQRT_HALF)).abs() < 1e-5);
        assert!((out[1] - (0.1 + 0.5 * SQRT_HALF + 0.4 * SQRT_HALF)).abs() < 1e-5);
    }

    #[test]
    fn noise_gate_holds_across_syllable_gaps_and_attenuates_quiet_floor() {
        let mut gs = GateState { env: 0.0, hold_frames: 0 };
        let mut floor = vec![0.004f32; 400];
        let p_floor = apply_noise_gate(&mut floor, NoiseGate::Low, &mut gs);
        assert!(p_floor < 0.012);
        assert!(floor.iter().all(|&x| x.abs() < 0.001));

        // Speech opens the gate smoothly and arms the 160 ms syllable hold.
        let mut speech = vec![0.25f32; 400];
        let p_speech = apply_noise_gate(&mut speech, NoiseGate::Low, &mut gs);
        assert!(p_speech > 0.20);
        assert!(gs.env > 0.95);
        assert!(gs.hold_frames > 7_000);

        // Brief 40 ms pause between syllables (1,920 frames) stays smoothly open without chatter!
        let mut brief_dip = vec![0.008f32; 1920 * 2];
        apply_noise_gate(&mut brief_dip, NoiseGate::Low, &mut gs);
        assert!(gs.env > 0.95, "gate chattered closed during 40 ms syllable pause: env={}", gs.env);
    }

    #[test]
    fn same_app_family_groups_game_and_browser_trees_without_grabbing_shells() {
        assert!(same_app_family(
            "valorant-win64-shipping",
            r"c:\riot games\valorant\live\shootergame\binaries\win64\valorant-win64-shipping.exe",
            "valorant",
            r"c:\riot games\valorant\live\valorant.exe",
        ));
        assert!(same_app_family("discord", r"c:\app\discord.exe", "discord", r"c:\app\discord.exe"));
        assert!(!same_app_family("valorant-win64-shipping", r"c:\riot\v.exe", "explorer", r"c:\windows\explorer.exe"));
        assert!(!same_app_family("cs2", r"c:\steam\steamapps\cs2.exe", "steam", r"c:\steam\steam.exe"));
    }

    #[test]
    fn soft_clip_is_linear_below_knee_and_bounded_above() {
        assert!((soft_clip(0.5) - 0.5).abs() < 1e-6);
        assert!((soft_clip(-0.8) + 0.8).abs() < 1e-6);
        assert!(soft_clip(10.0) <= 1.0 && soft_clip(10.0) > 0.99);
        assert!(soft_clip(-10.0) >= -1.0 && soft_clip(-10.0) < -0.99);
    }

    #[test]
    fn stale_probe_generation_does_not_clobber_active_vu() {
        let live = LiveAudioControls::from_cfg(&RecorderConfig::default());
        let g1 = live.begin_probe();
        assert!(g1 > 0);
        live.write_probe_vu(g1, 700, 400);
        assert_eq!(live.app_peak_vu.load(Relaxed), 700);
        assert_eq!(live.mic_peak_vu.load(Relaxed), 400);

        let g2 = live.begin_probe();
        assert_ne!(g1, g2);
        live.write_probe_vu(g2, 550, 250);
        live.write_probe_vu(g1, 0, 0);
        live.clear_probe_vu(g1);
        assert_eq!(live.app_peak_vu.load(Relaxed), 550);
        assert_eq!(live.mic_peak_vu.load(Relaxed), 250);

        live.clear_probe_vu(g2);
        assert_eq!(live.app_peak_vu.load(Relaxed), 0);
        assert_eq!(live.mic_peak_vu.load(Relaxed), 0);
    }

    #[test]
    fn loopback_silence_gap_then_gunshot_preserves_attack_without_mid_burst_underrun() {
        let mut fifo = SourceFifo::new();
        let mut out = Vec::new();
        // 500 ms silent game menu: pull blocks with zero packets pushed.
        for _ in 0..24 {
            fifo.pull_frames(AAC_BLOCK_FRAMES, &mut out);
        }
        assert!(fifo.was_underrun);
        // Sudden 10 ms gunshot burst (480 frames) arrives while clock is 32 ms ahead of written.
        let mut phase = 0usize;
        let mut make_10ms = || {
            let mut pkt = Vec::with_capacity(960);
            for _ in 0..480 {
                let s = 0.6 * (2.0 * std::f32::consts::PI * 1000.0 * phase as f32 / 48_000.0).sin();
                pkt.extend_from_slice(&[s, s]);
                phase += 1;
            }
            pkt
        };
        fifo.push_loopback_anchored(&make_10ms(), JITTER_CUSHION_FRAMES as usize);
        assert!(fifo.frames() >= JITTER_CUSHION_FRAMES as usize, "anchor cushion must restore full jitter margin");
        let mut captured = Vec::new();
        for _ in 0..20 {
            fifo.push_loopback_anchored(&make_10ms(), JITTER_CUSHION_FRAMES as usize);
            fifo.push_loopback_anchored(&make_10ms(), JITTER_CUSHION_FRAMES as usize);
            fifo.pull_frames(AAC_BLOCK_FRAMES, &mut out);
            captured.extend_from_slice(&out);
        }
        // Once onset begins, zero mid-burst silence holes across the next 300 ms!
        let onset = captured.chunks_exact(2).position(|p| p[0].abs() > 0.25).expect("gunshot onset missing");
        let end = (onset + 14_400).min(captured.len() / 2);
        let mut win_idx = onset;
        while win_idx + 240 <= end {
            let peak = (win_idx..win_idx + 240)
                .map(|i| captured[i * 2].abs())
                .fold(0.0f32, f32::max);
            assert!(peak > 0.45, "mid-gunshot underrun dip at frame {win_idx}: peak={peak}");
            win_idx += 240;
        }
    }

    #[test]
    fn clock_skew_fast_usb_mic_glides_without_clicks_or_overflow() {
        let mut fifo = SourceFifo::new();
        let mut out = Vec::new();
        // Start with 32 ms cushion filled.
        let freq = 440.0f32;
        let mut phase = 0usize;
        let mut make_sine = |n: usize| {
            let mut v = Vec::with_capacity(n * 2);
            for _ in 0..n {
                let s = 0.5 * (2.0 * std::f32::consts::PI * freq * phase as f32 / 48_000.0).sin();
                v.extend_from_slice(&[s, s]);
                phase += 1;
            }
            v
        };
        fifo.push_stereo(&make_sine(JITTER_CUSHION_FRAMES as usize));
        let theoretical_step = 0.5 * 2.0 * std::f32::consts::PI * freq / 48_000.0;
        let mut prev_s: Option<f32> = None;
        let mut max_step = 0.0f32;
        let mut max_buffered = 0usize;
        // 20 seconds of +0.16% fast USB crystal (~77 extra frames/sec = ~1,540 extra frames accumulated).
        for tick in 0..937 {
            let push_n = if tick % 13 == 0 { 1026 } else { 1025 };
            fifo.push_stereo(&make_sine(push_n));
            max_buffered = max_buffered.max(fifo.frames());
            fifo.pull_frames(AAC_BLOCK_FRAMES, &mut out);
            for p in out.chunks_exact(2) {
                if let Some(ps) = prev_s {
                    max_step = max_step.max((p[0] - ps).abs());
                }
                prev_s = Some(p[0]);
            }
        }
        assert!(max_buffered < (HZ as usize) * 120 / 1000, "FIFO overflowed to {max_buffered} frames");
        assert!(max_step <= theoretical_step * 1.35, "audible click detected: max_step={max_step}, expected<={}", theoretical_step * 1.35);
    }

    #[test]
    fn target_app_tracker_switches_from_launcher_to_spawned_game_pid() {
        let spec = AppTargetSpec {
            initial_pid: 100,
            target_hwnd: Some(500),
            exe_stem: "valorant".into(),
            exe_path: r"c:\riot games\valorant\live\valorant.exe".into(),
        };
        // Launcher PID 100 spawned Shipping game PID 250 in binaries\win64.
        let sessions = vec![
            ("dev-1".into(), 999, r"c:\apps\discord.exe".into()),
            ("dev-1".into(), 250, r"c:\riot games\valorant\live\shootergame\binaries\win64\valorant-win64-shipping.exe".into()),
        ];
        assert_eq!(match_spawned_game_pid(&spec, &sessions, None), Some(250));

        // If launcher exited and a fullscreen game window took focus with active audio, follow it.
        let spec_launcher = AppTargetSpec {
            initial_pid: 10,
            target_hwnd: None,
            exe_stem: "riotclientservices".into(),
            exe_path: r"c:\riot games\riot client\riotclientservices.exe".into(),
        };
        assert_eq!(
            match_spawned_game_pid(&spec_launcher, &sessions, Some((250, sessions[1].2.clone(), true))),
            Some(250)
        );
    }

    #[test]
    fn pick_secondary_loopback_selects_active_game_or_comms_device_and_respects_manual_override() {
        // Manual override disables dual-output auto capture.
        assert_eq!(
            pick_secondary_loopback_id("usb-1", "realtek", Some("comms-2"), &["hdmi-3".into()]),
            None
        );
        // Smart Auto picks active secondary game endpoint over default eCommunications.
        assert_eq!(
            pick_secondary_loopback_id("", "realtek", Some("comms-2"), &["realtek".into(), "hdmi-3".into()]),
            Some("hdmi-3".into())
        );
        // Smart Auto picks separate eCommunications headset when no other session endpoint is active.
        assert_eq!(
            pick_secondary_loopback_id("", "realtek", Some("comms-2"), &["realtek".into()]),
            Some("comms-2".into())
        );
        // Single device -> None (no duplicate loopback).
        assert_eq!(
            pick_secondary_loopback_id("", "realtek", Some("realtek"), &["realtek".into()]),
            None
        );
    }

    #[test]
    fn mix_to_pcm16_merges_primary_and_aux_loopback_with_soft_clip_headroom() {
        let app = vec![0.4f32, 0.4, 0.7, -0.7];
        let aux = vec![0.3f32, 0.3, 0.8, -0.8];
        let mut mic = vec![0.0f32; 4];
        let mut out = Vec::new();
        let mut gs = GateState::default();
        let (ap, _) = mix_to_pcm16_with_aux(&app, &aux, &mut mic, 1.0, 1.0, false, NoiseGate::Off, &mut gs, &mut out, None);
        assert!(ap > 0.99);
        let s0 = i16::from_le_bytes([out[0], out[1]]);
        let s2 = i16::from_le_bytes([out[4], out[5]]);
        // 0.4 + 0.3 = 0.7 linear (~22937)
        assert!((s0 - 22_937).abs() < 80, "s0={s0}");
        // 0.7 + 0.8 = 1.5 soft-clipped safely near full-scale headroom
        assert!(s2 > 31_000, "s2={s2}");
    }

    #[test]
    #[ignore]
    fn process_loopback_activates_on_live_windows() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            let pid = std::process::id();
            let mut stream = WasapiStream::open_process_loopback(pid).expect("process loopback");
            let mut buf = Vec::new();
            assert!(stream.read_f32(&mut buf));
            println!("process loopback activated OK for PID {pid}, drained {} samples", buf.len());
        }
    }
}
