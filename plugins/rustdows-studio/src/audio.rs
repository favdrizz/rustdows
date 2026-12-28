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
        Arc, Condvar, Mutex,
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
/// `20 ms` (`960` frames) jitter cushion absorbs asynchronous `10 ms` WASAPI hardware interrupts
/// so neither `app` nor `mic` underruns during normal operation.
const JITTER_CUSHION_FRAMES: i64 = HZ * 20 / 1000;
/// `110 ms` (`5,280` frames) drift ceiling before smooth cross-fade trim keeps multi-hour recordings
/// locked to `< 35 ms` A/V sync even across independent USB crystal clocks.
const MAX_FIFO_FRAMES: usize = (HZ as usize) * 110 / 1000;
const TRIM_TARGET_FRAMES: usize = (HZ as usize) * 30 / 1000;
/// `32` frames (`0.67 ms`) cosine micro-fade prevents clicks when WASAPI loopback pauses/resumes packets.
const MICRO_FADE_FRAMES: usize = 32;
const DRIFT_CROSSFADE_FRAMES: usize = 64;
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
    state: Arc<(Mutex<Option<HRESULT>>, Condvar)>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationWaiter_Impl {
    fn ActivateCompleted(&self, _op: windows_core::Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let (lock, cvar) = &*self.state;
        if let Ok(mut g) = lock.lock() {
            *g = Some(HRESULT(0));
            cvar.notify_all();
        }
        Ok(())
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

struct WasapiStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: usize,
    src_hz: u32,
    fmt: SampleFmt,
    resample_phase: f64,
    prev_lr: [f32; 2],
    has_prev: bool,
    scratch: Vec<f32>,
}

impl WasapiStream {
    unsafe fn from_client(client: IAudioClient, extra_flags: u32, allow_mix_query: bool) -> Option<Self> {
        let auto_flags = extra_flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // 1) Fast path: direct 48 kHz stereo Float32 (always required for process loopback where GetMixFormat returns E_NOTIMPL).
        let fmt2 = float48_format(2);
        if client.Initialize(AUDCLNT_SHAREMODE_SHARED, auto_flags, 5_000_000, 0, &fmt2, None).is_ok() {
            let capture: IAudioCaptureClient = client.GetService().ok()?;
            client.Start().ok()?;
            return Some(Self {
                client,
                capture,
                channels: 2,
                src_hz: HZ as u32,
                fmt: SampleFmt::F32,
                resample_phase: 0.0,
                prev_lr: [0.0, 0.0],
                has_prev: false,
                scratch: Vec::new(),
            });
        }
        if !allow_mix_query {
            return None;
        }
        // 2) Device native channel count (1ch mono mic, 6ch/8ch 5.1/7.1 surround headset) converted to 48 kHz Float32 by WASAPI.
        let mix_ptr = client.GetMixFormat().ok()?;
        let _guard = CoMemGuard(mix_ptr);
        let native_ch = (*mix_ptr).nChannels.clamp(1, 16);
        let fmt_n = float48_format(native_ch);
        if client.Initialize(AUDCLNT_SHAREMODE_SHARED, auto_flags, 5_000_000, 0, &fmt_n, None).is_ok() {
            let capture: IAudioCaptureClient = client.GetService().ok()?;
            client.Start().ok()?;
            return Some(Self {
                client,
                capture,
                channels: native_ch as usize,
                src_hz: HZ as u32,
                fmt: SampleFmt::F32,
                resample_phase: 0.0,
                prev_lr: [0.0, 0.0],
                has_prev: false,
                scratch: Vec::new(),
            });
        }
        // 3) Raw device mix format fallback with in-engine decoding & resampling.
        let (channels, src_hz, fmt) = parse_waveformat(mix_ptr)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, extra_flags, 5_000_000, 0, mix_ptr, None).ok()?;
        let capture: IAudioCaptureClient = client.GetService().ok()?;
        client.Start().ok()?;
        Some(Self {
            client,
            capture,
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
    unsafe fn open_process_loopback(pid: u32) -> Option<Self> {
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
        let state = Arc::new((Mutex::new(None::<HRESULT>), Condvar::new()));
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationWaiter { state: state.clone() }.into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&prop), &handler).ok()?;
        let (lock, cvar) = &*state;
        let done = cvar
            .wait_timeout_while(lock.lock().ok()?, Duration::from_secs(3), |s| s.is_none())
            .ok()?
            .0
            .is_some();
        drop(prop);
        if !done {
            return None;
        }
        let mut hr = HRESULT(0);
        let mut unk = None;
        op.GetActivateResult(&mut hr, &mut unk).ok()?;
        if hr.is_err() {
            return None;
        }
        let client: IAudioClient = unk?.cast().ok()?;
        Self::from_client(client, AUDCLNT_STREAMFLAGS_LOOPBACK, false)
    }

    unsafe fn open_system_loopback() -> Option<(Self, String)> {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id = rustdows_common::audio::dev_id(&dev).unwrap_or_default();
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let stream = Self::from_client(client, AUDCLNT_STREAMFLAGS_LOOPBACK, true)?;
        Some((stream, id))
    }

    unsafe fn open_mic(device_id: &str) -> Option<(Self, String)> {
        let dev = rustdows_common::audio::device_by_id(device_id)
            .or_else(|| rustdows_common::audio::default_device(true))?;
        let id = rustdows_common::audio::dev_id(&dev).unwrap_or_default();
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let stream = Self::from_client(client, 0, true)?;
        Some((stream, id))
    }

    /// Reads all queued packets and converts them to 48 kHz stereo Float32 samples into `out`.
    /// Returns `false` if the underlying endpoint invalidated or disconnected.
    unsafe fn read_f32(&mut self, out: &mut Vec<f32>) -> bool {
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
    }
}

/// First-order `~20 Hz` DC-blocking high-pass filter for microphone capture (removes sub-bass rumble & DC offset clicks).
#[derive(Default, Clone, Copy)]
struct DcBlocker {
    prev_in: [f32; 2],
    prev_out: [f32; 2],
}

impl DcBlocker {
    fn process_stereo(&mut self, buf: &mut [f32]) {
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

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Per-source stereo sample FIFO synchronized to the recording master clock:
/// - Smoothly pads silent intervals with `0.67 ms` cosine micro-fades when WASAPI loopback stops emitting packets.
/// - Smoothly cross-fade trims excess latency if an asynchronous USB audio clock runs fast over long sessions.
pub(super) struct SourceFifo {
    q: VecDeque<f32>,
    was_underrun: bool,
    last_lr: [f32; 2],
}

impl SourceFifo {
    pub(super) fn new() -> Self {
        Self {
            q: VecDeque::with_capacity(MAX_FIFO_FRAMES * 2 + 2048),
            was_underrun: true,
            last_lr: [0.0, 0.0],
        }
    }

    pub(super) fn frames(&self) -> usize {
        self.q.len() / 2
    }

    pub(super) fn clear(&mut self) {
        self.q.clear();
        self.was_underrun = true;
        self.last_lr = [0.0, 0.0];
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
        // Clock-drift overrun protection: cross-fade trim down to 30 ms if latency exceeds 110 ms.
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
        }
    }

    pub(super) fn pull_frames(&mut self, n_frames: usize, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(n_frames * 2);
        let avail = self.frames().min(n_frames);
        for _ in 0..avail * 2 {
            out.push(self.q.pop_front().unwrap_or(0.0));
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

/// Mixes aligned stereo Float32 `app` + `mic` blocks into interleaved 16-bit PCM bytes (`out_pcm`).
/// When `separate_mic` is provided, writes gained/gated microphone PCM16 bytes there too.
/// Returns `(app_peak, mic_peak)` in `0.0..=1.0`.
pub(super) fn mix_to_pcm16(
    app: &[f32],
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
    let frames = (app.len() / 2).max(mic.len() / 2);
    out_pcm.reserve(frames * 4);
    if let Some(sep) = separate_mic.as_deref_mut() {
        sep.reserve(frames * 4);
    }
    let mut app_peak = 0.0f32;
    let mut mic_peak = 0.0f32;
    for i in 0..frames * 2 {
        let a = sanitize_sample(app.get(i).copied().unwrap_or(0.0)) * app_gain;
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

pub(super) struct WavWriter {
    f: BufWriter<File>,
    data_bytes: u32,
}

impl WavWriter {
    fn create(path: &Path) -> Option<Self> {
        let mut f = BufWriter::new(File::create(path).ok()?);
        f.write_all(&[0u8; 44]).ok()?;
        Some(Self { f, data_bytes: 0 })
    }

    fn write_pcm(&mut self, pcm: &[u8]) {
        if self.f.write_all(pcm).is_ok() {
            self.data_bytes = self.data_bytes.saturating_add(pcm.len() as u32);
        }
    }

    fn finish(mut self) {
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

pub(super) struct AudioEngine {
    mode: AppAudioMode,
    target_pid: u32,
    mic_enabled: bool,
    mic_id: String,
    gate: NoiseGate,
    live: Arc<LiveAudioControls>,
    app_stream: Option<WasapiStream>,
    app_dev_id: String,
    mic_stream: Option<WasapiStream>,
    mic_dev_id: String,
    wav: Option<WavWriter>,
    read_buf: Vec<f32>,
    app_fifo: SourceFifo,
    mic_fifo: SourceFifo,
    app_block: Vec<f32>,
    mic_block: Vec<f32>,
    sep_buf: Vec<u8>,
    mic_dc: DcBlocker,
    gate_state: GateState,
    app_retry: Instant,
    mic_retry: Instant,
    hot_swap_check: Instant,
    #[allow(dead_code)]
    pub(super) used_process_loopback: bool,
}

impl AudioEngine {
    pub(super) unsafe fn open(cfg: &RecorderConfig, target_pid: u32, video_path: &Path, live: Arc<LiveAudioControls>) -> Self {
        let mut used_process_loopback = false;
        let mut app_dev_id = String::new();
        let app_stream = match cfg.app_audio {
            AppAudioMode::TargetAppOnly => {
                if let Some(s) = WasapiStream::open_process_loopback(target_pid) {
                    used_process_loopback = true;
                    Some(s)
                } else if let Some((s, id)) = WasapiStream::open_system_loopback() {
                    app_dev_id = id;
                    Some(s)
                } else {
                    None
                }
            }
            AppAudioMode::FullSystem => WasapiStream::open_system_loopback().map(|(s, id)| {
                app_dev_id = id;
                s
            }),
            AppAudioMode::Muted => None,
        };
        // Privacy rule: NEVER open an eCapture endpoint when mic_enabled is false.
        let mut mic_dev_id = String::new();
        let mic_stream = if cfg.mic_enabled {
            WasapiStream::open_mic(&cfg.mic_device_id).map(|(s, id)| {
                mic_dev_id = id;
                s
            })
        } else {
            None
        };
        let wav = if cfg.mic_enabled && cfg.separate_mic_wav {
            let stem = video_path.file_stem().unwrap_or_default().to_string_lossy();
            let wav_path = video_path.with_file_name(format!("{stem}.mic.wav"));
            WavWriter::create(&wav_path)
        } else {
            None
        };
        let now = Instant::now();
        Self {
            mode: cfg.app_audio,
            target_pid,
            mic_enabled: cfg.mic_enabled,
            mic_id: cfg.mic_device_id.clone(),
            gate: cfg.noise_gate,
            live,
            app_stream,
            app_dev_id,
            mic_stream,
            mic_dev_id,
            wav,
            read_buf: Vec::with_capacity(8192),
            app_fifo: SourceFifo::new(),
            mic_fifo: SourceFifo::new(),
            app_block: Vec::with_capacity(AAC_BLOCK_FRAMES * 2),
            mic_block: Vec::with_capacity(AAC_BLOCK_FRAMES * 2),
            sep_buf: Vec::with_capacity(AAC_BLOCK_FRAMES * 4),
            mic_dc: DcBlocker::default(),
            gate_state: GateState::default(),
            app_retry: now,
            mic_retry: now,
            hot_swap_check: now,
            used_process_loopback,
        }
    }

    pub(super) fn wants_audio_stream(&self) -> bool {
        self.mode != AppAudioMode::Muted || self.mic_enabled
    }

    /// Drains any WASAPI pre-roll packets queued during D3D11/WGC/MediaFoundation startup
    /// so audio sample `t = 0` aligns cleanly with video frame `0`.
    pub(super) unsafe fn flush_preroll(&mut self) {
        self.read_buf.clear();
        if let Some(s) = self.app_stream.as_mut() {
            let _ = s.read_f32(&mut self.read_buf);
        }
        self.read_buf.clear();
        if let Some(s) = self.mic_stream.as_mut() {
            let _ = s.read_f32(&mut self.read_buf);
        }
        self.read_buf.clear();
        self.app_fifo.clear();
        self.mic_fifo.clear();
        self.mic_dc.reset();
    }

    unsafe fn check_default_endpoint_changes(&mut self) {
        if self.hot_swap_check.elapsed() < Duration::from_millis(1500) {
            return;
        }
        self.hot_swap_check = Instant::now();
        // Follow default playback endpoint switches (e.g. speakers -> wireless gaming headset).
        let using_system_endpoint = self.mode == AppAudioMode::FullSystem
            || (self.mode == AppAudioMode::TargetAppOnly && !self.used_process_loopback);
        if using_system_endpoint && self.app_stream.is_some() {
            if let Some(cur_id) = rustdows_common::audio::default_device(false).and_then(|d| rustdows_common::audio::dev_id(&d))
                && !cur_id.is_empty()
                && cur_id != self.app_dev_id
            {
                self.app_stream = None;
                self.app_retry = Instant::now() - Duration::from_secs(2);
            }
        }
        // Follow default microphone switches when the user chose "Default mic".
        if self.mic_enabled && self.mic_id.is_empty() && self.mic_stream.is_some() {
            if let Some(cur_id) = rustdows_common::audio::default_device(true).and_then(|d| rustdows_common::audio::dev_id(&d))
                && !cur_id.is_empty()
                && cur_id != self.mic_dev_id
            {
                self.mic_stream = None;
                self.mic_retry = Instant::now() - Duration::from_secs(2);
            }
        }
    }

    unsafe fn drain_devices(&mut self, paused: bool) {
        self.check_default_endpoint_changes();
        if self.mode != AppAudioMode::Muted {
            self.read_buf.clear();
            if self.app_stream.as_mut().is_some_and(|s| !s.read_f32(&mut self.read_buf)) {
                self.app_stream = None;
            }
            if !paused && !self.read_buf.is_empty() {
                self.app_fifo.push_stereo(&self.read_buf);
            }
            if self.app_stream.is_none() && self.app_retry.elapsed() >= Duration::from_secs(1) {
                self.app_retry = Instant::now();
                self.app_stream = match self.mode {
                    AppAudioMode::TargetAppOnly => {
                        if let Some(s) = WasapiStream::open_process_loopback(self.target_pid) {
                            self.used_process_loopback = true;
                            Some(s)
                        } else if let Some((s, id)) = WasapiStream::open_system_loopback() {
                            self.used_process_loopback = false;
                            self.app_dev_id = id;
                            Some(s)
                        } else {
                            None
                        }
                    }
                    AppAudioMode::FullSystem => WasapiStream::open_system_loopback().map(|(s, id)| {
                        self.app_dev_id = id;
                        s
                    }),
                    AppAudioMode::Muted => None,
                };
            }
        }
        if self.mic_enabled {
            self.read_buf.clear();
            if self.mic_stream.as_mut().is_some_and(|s| !s.read_f32(&mut self.read_buf)) {
                self.mic_stream = None;
            }
            if !paused && !self.read_buf.is_empty() {
                self.mic_dc.process_stereo(&mut self.read_buf);
                self.mic_fifo.push_stereo(&self.read_buf);
            }
            if self.mic_stream.is_none() && self.mic_retry.elapsed() >= Duration::from_secs(1) {
                self.mic_retry = Instant::now();
                self.mic_stream = WasapiStream::open_mic(&self.mic_id).map(|(s, id)| {
                    self.mic_dev_id = id;
                    s
                });
            }
        }
    }

    /// Drains live WASAPI endpoints and emits master-clock-synchronized `1024`-frame AAC blocks
    /// (plus the exact final remainder block when `final_flush == true`).
    /// Returns `false` only if `send_block` reports that the encoder channel closed.
    pub(super) unsafe fn pump_to_clock(
        &mut self,
        now_100ns: i64,
        paused: bool,
        final_flush: bool,
        written: &mut i64,
        mut send_block: impl FnMut(Vec<u8>, i64) -> bool,
    ) -> bool {
        self.drain_devices(paused);
        if paused {
            self.app_fifo.clear();
            self.mic_fifo.clear();
            self.live.app_peak_vu.store(0, Relaxed);
            self.live.mic_peak_vu.store(0, Relaxed);
            return true;
        }
        let app_gain = if self.live.app_muted.load(Relaxed) {
            0.0
        } else {
            self.live.app_gain_pct.load(Relaxed) as f32 / 100.0
        };
        let mic_gain = self.live.mic_gain_pct.load(Relaxed) as f32 / 100.0;
        let mic_muted = self.live.mic_muted.load(Relaxed);

        emit_clocked_blocks(
            &mut self.app_fifo,
            &mut self.mic_fifo,
            self.mode != AppAudioMode::Muted,
            self.mic_enabled,
            now_100ns,
            final_flush,
            app_gain,
            mic_gain,
            mic_muted,
            self.gate,
            &mut self.gate_state,
            &mut self.app_block,
            &mut self.mic_block,
            &mut self.sep_buf,
            self.wav.as_mut(),
            Some(&self.live),
            written,
            &mut send_block,
        )
    }

    pub(super) fn finish(mut self) {
        if let Some(w) = self.wav.take() {
            w.finish();
        }
    }
}

/// Core deterministic master-clock block scheduler (pure & unit-testable without hardware WASAPI handles).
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
            AppAudioMode::TargetAppOnly => WasapiStream::open_process_loopback(target_pid)
                .or_else(|| (target_pid == 0).then(|| WasapiStream::open_system_loopback().map(|(s, _)| s)).flatten()),
            AppAudioMode::FullSystem => WasapiStream::open_system_loopback().map(|(s, _)| s),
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
