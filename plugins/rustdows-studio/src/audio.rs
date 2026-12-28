//! Per-application WASAPI process loopback (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`),
//! full-system loopback, optional microphone capture, live VU meters, DSP Float32 mixer,
//! smooth noise gate, soft clipper, and optional separate `.mic.wav` stem writer.
//!
//! 100% documented Windows audio APIs — zero DLL injection, zero driver, zero Vanguard conflict.
//! Privacy guarantee: when `mic_enabled == false`, no `eCapture` endpoint is ever opened.

use super::{
    cfg::{AppAudioMode, NoiseGate, RecorderConfig},
    plan::HZ,
};
use std::{
    collections::HashSet,
    ffi::c_void,
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    mem::{size_of, zeroed},
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use windows::{
    Win32::{
        Media::Audio::*,
        System::{
            Com::{
                BLOB, CLSCTX_ALL, CoCreateInstance,
                StructuredStorage::PROPVARIANT,
            },
            Variant::VT_BLOB,
        },
        UI::WindowsAndMessaging::{
            GW_OWNER, GetClassNameW, GetWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
            IsIconic, IsWindowVisible,
        },
    },
    core::{HRESULT, Interface, implement},
};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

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
        // Skip hidden tool/overlay monitor windows (e.g. RzMonitorForegroundWindow, NVIDIA overlay, tiny helpers).
        let ex = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongW(w.0, windows_sys::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) as u32;
        if (ex & windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW) != 0 {
            return true.into();
        }
        let iconic = IsIconic(w).as_bool();
        if !iconic {
            let mut rc = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(w.0, &mut rc) == 0 || rc.right - rc.left < 160 || rc.bottom - rc.top < 120 {
                return true.into();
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
        if title.is_empty() || title.starts_with("RzMonitor") || title == "NVIDIA GeForce Overlay" || title == "Windows Input Experience" {
            return true.into();
        }
        let exe = crate::exe_of(w.0);
        let exe_stem = Path::new(&exe)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        ctx.out.push(AppTarget { hwnd: w.0 as isize, pid, title, exe: exe_stem, is_iconic: iconic });
        true.into()
    }
    let mut ctx = Ctx { out: Vec::new(), seen_pid: HashSet::new() };
    let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(Some(cb), windows::Win32::Foundation::LPARAM(&mut ctx as *mut _ as isize));
    ctx.out
}

/// Float32 stereo 48 kHz format descriptor passed directly to WASAPI (critical for process loopback where `GetMixFormat` returns `E_NOTIMPL`).
fn float48_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: 2,
        nSamplesPerSec: HZ as u32,
        nAvgBytesPerSec: HZ as u32 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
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

struct WasapiStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl WasapiStream {
    unsafe fn from_client(client: IAudioClient, extra_flags: u32) -> Option<Self> {
        let fmt = float48_format();
        let flags = extra_flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &fmt, None).ok()?; // 500 ms ring
        let capture: IAudioCaptureClient = client.GetService().ok()?;
        client.Start().ok()?;
        Some(Self { client, capture })
    }

    /// Opens per-application process loopback including all child audio subprocesses of `pid`.
    unsafe fn open_process_loopback(pid: u32) -> Option<Self> {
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
        // Allocate BLOB payload with CoTaskMemAlloc so PROPVARIANT's Drop (`PropVariantClear` -> `CoTaskMemFree`)
        // never frees a stack pointer!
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
        // CRITICAL: Never call client.GetMixFormat() on process loopback (returns E_NOTIMPL).
        Self::from_client(client, AUDCLNT_STREAMFLAGS_LOOPBACK)
    }

    unsafe fn open_system_loopback() -> Option<Self> {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        Self::from_client(client, AUDCLNT_STREAMFLAGS_LOOPBACK)
    }

    unsafe fn open_mic(device_id: &str) -> Option<Self> {
        let dev = rustdows_common::audio::device_by_id(device_id)
            .or_else(|| rustdows_common::audio::default_device(true))?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        Self::from_client(client, 0)
    }

    /// Reads all queued 48 kHz stereo Float32 samples into `out`. Returns `false` if device disconnected.
    unsafe fn read_f32(&self, out: &mut Vec<f32>) -> bool {
        loop {
            let Ok(waiting) = self.capture.GetNextPacketSize() else { return false };
            if waiting == 0 {
                return true;
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            if self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                return false;
            }
            let samples = frames as usize * 2;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                out.resize(out.len() + samples, 0.0);
            } else {
                let slice = std::slice::from_raw_parts(data.cast::<f32>(), samples);
                out.extend_from_slice(slice);
            }
            if self.capture.ReleaseBuffer(frames).is_err() {
                return false;
            }
        }
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Smooth knee soft-limiter mapping Float32 into `[-1.0, 1.0]` without harsh digital clipping.
pub(super) fn soft_clip(x: f32) -> f32 {
    if x.abs() <= 0.85 {
        x
    } else {
        x.signum() * (0.85 + 0.15 * ((x.abs() - 0.85) / 0.15).tanh())
    }
}

/// Applies noise gate hysteresis to a stereo mic buffer, returning peak amplitude (`0.0..=1.0`).
pub(super) fn apply_noise_gate(buf: &mut [f32], gate: NoiseGate, open_env: &mut f32) -> f32 {
    let thresh = gate.threshold();
    let mut peak = 0.0f32;
    for pair in buf.chunks_exact_mut(2) {
        let lvl = pair[0].abs().max(pair[1].abs());
        if lvl > peak {
            peak = lvl;
        }
        if thresh > 0.0 {
            let target = if lvl >= thresh { 1.0 } else { 0.0 };
            let coef = if target > *open_env { 0.15 } else { 0.0025 }; // fast attack, smooth release
            *open_env += (target - *open_env) * coef;
            pair[0] *= *open_env;
            pair[1] *= *open_env;
        }
    }
    peak.clamp(0.0, 1.5)
}

/// Mixes stereo Float32 `app` + `mic` into interleaved 16-bit PCM bytes (`out_pcm`).
/// When `separate_mic` is provided, writes gained/gated microphone PCM16 bytes there too.
/// Returns `(app_peak, mic_peak)` in `0.0..=1.0`.
pub(super) fn mix_to_pcm16(
    app: &[f32],
    mic: &mut [f32],
    app_gain: f32,
    mic_gain: f32,
    mic_muted: bool,
    gate: NoiseGate,
    gate_env: &mut f32,
    out_pcm: &mut Vec<u8>,
    mut separate_mic: Option<&mut Vec<u8>>,
) -> (f32, f32) {
    let raw_mic_peak = apply_noise_gate(mic, gate, gate_env);
    let eff_mic_gain = if mic_muted { 0.0 } else { mic_gain };
    let frames = (app.len() / 2).max(mic.len() / 2);
    out_pcm.reserve(frames * 4);
    if let Some(sep) = separate_mic.as_deref_mut() {
        sep.reserve(frames * 4);
    }
    let mut app_peak = 0.0f32;
    let mut mic_peak = 0.0f32;
    for i in 0..frames * 2 {
        let a = app.get(i).copied().unwrap_or(0.0) * app_gain;
        let m = mic.get(i).copied().unwrap_or(0.0) * eff_mic_gain;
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

struct WavWriter {
    f: BufWriter<File>,
    data_bytes: u32,
}

impl WavWriter {
    fn create(path: &Path) -> Option<Self> {
        let mut f = BufWriter::new(File::create(path).ok()?);
        // Placeholder 44-byte RIFF/WAV header for 48 kHz 16-bit stereo PCM.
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
    mic_stream: Option<WasapiStream>,
    wav: Option<WavWriter>,
    app_buf: Vec<f32>,
    mic_buf: Vec<f32>,
    sep_buf: Vec<u8>,
    gate_env: f32,
    app_retry: std::time::Instant,
    mic_retry: std::time::Instant,
    #[allow(dead_code)]
    pub(super) used_process_loopback: bool,
}

impl AudioEngine {
    pub(super) unsafe fn open(cfg: &RecorderConfig, target_pid: u32, video_path: &Path, live: Arc<LiveAudioControls>) -> Self {
        let mut used_process_loopback = false;
        let app_stream = match cfg.app_audio {
            AppAudioMode::TargetAppOnly => {
                if let Some(s) = WasapiStream::open_process_loopback(target_pid) {
                    used_process_loopback = true;
                    Some(s)
                } else {
                    WasapiStream::open_system_loopback()
                }
            }
            AppAudioMode::FullSystem => WasapiStream::open_system_loopback(),
            AppAudioMode::Muted => None,
        };
        // Privacy rule: NEVER open an eCapture endpoint when mic_enabled is false.
        let mic_stream = if cfg.mic_enabled {
            WasapiStream::open_mic(&cfg.mic_device_id)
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
        let now = std::time::Instant::now();
        Self {
            mode: cfg.app_audio,
            target_pid,
            mic_enabled: cfg.mic_enabled,
            mic_id: cfg.mic_device_id.clone(),
            gate: cfg.noise_gate,
            live,
            app_stream,
            mic_stream,
            wav,
            app_buf: Vec::with_capacity(8192),
            mic_buf: Vec::with_capacity(8192),
            sep_buf: Vec::with_capacity(16384),
            gate_env: 1.0,
            app_retry: now,
            mic_retry: now,
            used_process_loopback,
        }
    }

    pub(super) fn wants_audio_stream(&self) -> bool {
        self.mode != AppAudioMode::Muted || self.mic_enabled
    }

    /// Drains any WASAPI pre-roll packets queued during D3D11/WGC/MediaFoundation startup
    /// so audio sample `t = 0` aligns cleanly with video frame `0`.
    pub(super) unsafe fn flush_preroll(&mut self) {
        self.app_buf.clear();
        self.mic_buf.clear();
        if let Some(s) = self.app_stream.as_ref() {
            let _ = s.read_f32(&mut self.app_buf);
        }
        if let Some(s) = self.mic_stream.as_ref() {
            let _ = s.read_f32(&mut self.mic_buf);
        }
        self.app_buf.clear();
        self.mic_buf.clear();
    }

    /// Reads active audio sources, mixes them into `out_pcm`, updates live VU meters, and drains unused buffers while paused.
    pub(super) unsafe fn pump(&mut self, paused: bool, out_pcm: &mut Vec<u8>) {
        self.app_buf.clear();
        self.mic_buf.clear();
        self.sep_buf.clear();
        if self.mode != AppAudioMode::Muted {
            if self.app_stream.as_ref().is_some_and(|s| !s.read_f32(&mut self.app_buf)) {
                self.app_stream = None;
            }
            if self.app_stream.is_none() && self.app_retry.elapsed() > Duration::from_secs(1) {
                self.app_retry = std::time::Instant::now();
                self.app_stream = match self.mode {
                    AppAudioMode::TargetAppOnly => WasapiStream::open_process_loopback(self.target_pid).or_else(|| WasapiStream::open_system_loopback()),
                    AppAudioMode::FullSystem => WasapiStream::open_system_loopback(),
                    AppAudioMode::Muted => None,
                };
            }
        }
        if self.mic_enabled {
            if self.mic_stream.as_ref().is_some_and(|s| !s.read_f32(&mut self.mic_buf)) {
                self.mic_stream = None;
            }
            if self.mic_stream.is_none() && self.mic_retry.elapsed() > Duration::from_secs(1) {
                self.mic_retry = std::time::Instant::now();
                self.mic_stream = WasapiStream::open_mic(&self.mic_id);
            }
        }
        let app_gain = if self.live.app_muted.load(Relaxed) { 0.0 } else { self.live.app_gain_pct.load(Relaxed) as f32 / 100.0 };
        let mic_gain = self.live.mic_gain_pct.load(Relaxed) as f32 / 100.0;
        let mic_muted = self.live.mic_muted.load(Relaxed);
        if paused {
            self.live.app_peak_vu.store(0, Relaxed);
            self.live.mic_peak_vu.store(0, Relaxed);
            return;
        }
        if self.app_buf.is_empty() && self.mic_buf.is_empty() {
            return;
        }
        let sep_opt = self.wav.is_some().then_some(&mut self.sep_buf);
        let (ap, mp) = mix_to_pcm16(&self.app_buf, &mut self.mic_buf, app_gain, mic_gain, mic_muted, self.gate, &mut self.gate_env, out_pcm, sep_opt);
        self.live.app_peak_vu.store((ap * 1000.0).round() as u32, Relaxed);
        self.live.mic_peak_vu.store((mp * 1000.0).round() as u32, Relaxed);
        if let Some(w) = self.wav.as_mut() {
            if !self.sep_buf.is_empty() {
                w.write_pcm(&self.sep_buf);
            }
        }
    }

    pub(super) fn finish(mut self) {
        if let Some(w) = self.wav.take() {
            w.finish();
        }
    }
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
            AppAudioMode::TargetAppOnly => WasapiStream::open_process_loopback(target_pid),
            AppAudioMode::FullSystem => WasapiStream::open_system_loopback(),
            AppAudioMode::Muted => None,
        }
    };
    let mut mic_s = if !stop.load(Relaxed) && mic_enabled { WasapiStream::open_mic(mic_id) } else { None };
    let (mut ab, mut mb) = (Vec::with_capacity(4096), Vec::with_capacity(4096));
    while !stop.load(Relaxed) && live.probe_gen.load(Relaxed) == my_gen {
        ab.clear();
        mb.clear();
        if let Some(s) = app_s.as_ref() {
            if !s.read_f32(&mut ab) {
                app_s = None;
            }
        }
        if let Some(s) = mic_s.as_ref() {
            if !s.read_f32(&mut mb) {
                mic_s = None;
            }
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
    fn mixer_applies_gains_mute_and_soft_limits() {
        let app = vec![0.5f32, 0.5, 1.0, -1.0];
        let mut mic = vec![0.4f32, 0.4, 0.8, -0.8];
        let mut out = Vec::new();
        let mut sep = Vec::new();
        let mut env = 1.0;
        let (ap, mp) = mix_to_pcm16(&app, &mut mic, 1.0, 1.5, false, NoiseGate::Off, &mut env, &mut out, Some(&mut sep));
        assert_eq!(out.len(), 8);
        assert_eq!(sep.len(), 8);
        assert!(ap > 0.9 && mp > 0.9);
        // Combined peak (1.0 + 1.2 = 2.2) must soft-clip smoothly without wrapping around i16.
        let s2 = i16::from_le_bytes([out[4], out[5]]);
        let s3 = i16::from_le_bytes([out[6], out[7]]);
        assert!(s2 > 31_000);
        assert!(s3 < -31_000);

        // Muted microphone leaves zero signal in mixed and separate track.
        out.clear();
        sep.clear();
        let (_, mp_muted) = mix_to_pcm16(&[0.0, 0.0], &mut [0.5, 0.5], 1.0, 1.0, true, NoiseGate::Off, &mut env, &mut out, Some(&mut sep));
        assert_eq!(mp_muted, 0.0);
        assert_eq!(out, vec![0, 0, 0, 0]);
        assert_eq!(sep, vec![0, 0, 0, 0]);
    }

    #[test]
    fn noise_gate_attenuates_quiet_floor_and_opens_for_speech() {
        let mut env = 0.0;
        let mut floor = vec![0.005f32; 200];
        let p_floor = apply_noise_gate(&mut floor, NoiseGate::Low, &mut env);
        assert!(p_floor < 0.012);
        assert!(floor.iter().all(|&x| x.abs() < 0.001));

        let mut speech = vec![0.2f32; 200];
        let p_speech = apply_noise_gate(&mut speech, NoiseGate::Low, &mut env);
        assert!(p_speech > 0.15);
        assert!(speech[199] > 0.15);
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
        // A stale probe exiting late must never overwrite or clear the active probe's meters.
        live.write_probe_vu(g1, 0, 0);
        live.clear_probe_vu(g1);
        assert_eq!(live.app_peak_vu.load(Relaxed), 550);
        assert_eq!(live.mic_peak_vu.load(Relaxed), 250);

        // Only the current generation clears its meters on shutdown.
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
            let stream = WasapiStream::open_process_loopback(pid);
            assert!(stream.is_some(), "ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK) failed for PID {pid}");
            let mut buf = Vec::new();
            assert!(stream.unwrap().read_f32(&mut buf));
            println!("process loopback activated OK for PID {pid}, drained {} samples", buf.len());
        }
    }
}
