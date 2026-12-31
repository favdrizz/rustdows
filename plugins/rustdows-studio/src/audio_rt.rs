//! Dedicated real-time MMCSS `"Pro Audio"` WASAPI capture & mixer thread decoupled from GPU capture.
//!
//! Guarantees uninterrupted game + chat + microphone audio even during Alt+Tab, DXGI `ACCESS_LOST`,
//! Exclusive Fullscreen transitions, or GPU encoder backpressure across all Windows PCs/laptops.

use super::{
    audio::{
        AAC_BLOCK_FRAMES, AppTargetSpec, DcBlocker, GateState, JITTER_CUSHION_FRAMES,
        LiveAudioControls, PendingProcessLoopback, SourceFifo, WasapiStream, WavWriter,
        comm_default_render_id, foreground_app_audio_hint, list_active_audio_sessions,
        match_spawned_game_pid, mix_to_pcm16_with_aux, pick_secondary_loopback_id,
        resolve_audio_tree_pid,
    },
    cfg::{AppAudioMode, NoiseGate, RecorderConfig},
    plan::{HZ, SharedClock},
};
use std::{
    collections::HashSet,
    mem::zeroed,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{
            AtomicBool, AtomicI64, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::Audio::{
            DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
            IMMNotificationClient_Impl, MMDeviceEnumerator,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::{PCWSTR, Result as WinResult, implement},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{
        LibraryLoader::{GetProcAddress, LoadLibraryExW},
        Threading::{
            CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority,
            THREAD_PRIORITY_TIME_CRITICAL, WaitForMultipleObjects,
        },
    },
};

pub(super) const POOL_INITIAL: usize = 16;
const POOL_MAX: usize = 32;
const DEFAULT_PCM_CAP: usize = AAC_BLOCK_FRAMES * 4;
const AVRT_PRIORITY_CRITICAL: i32 = 2;

/// Zero-allocation recycling pool for `1024`-frame stereo PCM16 audio blocks passed from
/// `rustdows-audio-rt` to `rustdows-encoder`.
pub(super) struct AudioPacketPool {
    free: Mutex<Vec<Vec<u8>>>,
    reused: AtomicUsize,
}

impl AudioPacketPool {
    pub(super) fn new(initial: usize) -> Self {
        let mut free = Vec::with_capacity(POOL_MAX);
        for _ in 0..initial.min(POOL_MAX) {
            free.push(Vec::with_capacity(DEFAULT_PCM_CAP));
        }
        Self { free: Mutex::new(free), reused: AtomicUsize::new(0) }
    }

    pub(super) fn take(&self, min_cap: usize) -> Vec<u8> {
        let mut g = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut buf) = g.pop() {
            buf.clear();
            if buf.capacity() < min_cap {
                buf.reserve(min_cap - buf.capacity());
            }
            self.reused.fetch_add(1, Relaxed);
            buf
        } else {
            Vec::with_capacity(min_cap.max(DEFAULT_PCM_CAP))
        }
    }

    pub(super) fn recycle(&self, mut buf: Vec<u8>) {
        buf.clear();
        let mut g = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() < POOL_MAX {
            g.push(buf);
        }
    }

    #[cfg(test)]
    pub(super) fn reused_count(&self) -> usize {
        self.reused.load(Relaxed)
    }

    #[cfg(test)]
    pub(super) fn free_len(&self) -> usize {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Decoupled PCM16 stereo audio message delivered on the encoder's priority audio channel.
pub(super) struct AudioMsg {
    pub(super) pcm: Vec<u8>,
    pub(super) from: i64,
}

/// Dynamically binds the current thread to Windows MMCSS `"Pro Audio"` with critical priority
/// via `avrt.dll`, falling back to `THREAD_PRIORITY_TIME_CRITICAL` if MMCSS is unavailable.
struct MmcssGuard {
    handle: isize,
    revert: Option<unsafe extern "system" fn(isize) -> i32>,
}

impl MmcssGuard {
    unsafe fn enter_pro_audio() -> Self {
        let dll = LoadLibraryExW(crate::wide("avrt.dll").as_ptr(), null_mut(), 0x800);
        if !dll.is_null() {
            type SetCharsFn = unsafe extern "system" fn(*const u16, *mut u32) -> isize;
            type SetPrioFn = unsafe extern "system" fn(isize, i32) -> i32;
            type RevertFn = unsafe extern "system" fn(isize) -> i32;
            if let (Some(sc), Some(sp), Some(rv)) = (
                GetProcAddress(dll, c"AvSetMmThreadCharacteristicsW".as_ptr().cast()),
                GetProcAddress(dll, c"AvSetMmThreadPriority".as_ptr().cast()),
                GetProcAddress(dll, c"AvRevertMmThreadCharacteristics".as_ptr().cast()),
            ) {
                let set_chars: SetCharsFn = std::mem::transmute(sc);
                let set_prio: SetPrioFn = std::mem::transmute(sp);
                let revert: RevertFn = std::mem::transmute(rv);
                let mut task_idx = 0u32;
                let h = set_chars(crate::wide("Pro Audio").as_ptr(), &mut task_idx);
                if h != 0 {
                    let _ = set_prio(h, AVRT_PRIORITY_CRITICAL);
                    return Self { handle: h, revert: Some(revert) };
                }
            }
        }
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        Self { handle: 0, revert: None }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if self.handle != 0
            && let Some(revert) = self.revert
        {
            unsafe {
                let _ = revert(self.handle);
            }
        }
    }
}

/// Immediate 0 ms WASAPI endpoint notification listener (headset plug/unplug, Bluetooth swap, default change).
#[implement(IMMNotificationClient)]
struct EndpointChangeNotifier {
    changed: Arc<AtomicBool>,
    wake_event: isize,
}

impl EndpointChangeNotifier {
    fn trigger(&self) {
        self.changed.store(true, Release);
        if self.wake_event != 0 {
            unsafe {
                SetEvent(self.wake_event as HANDLE);
            }
        }
    }
}

impl IMMNotificationClient_Impl for EndpointChangeNotifier_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _new_state: DEVICE_STATE) -> WinResult<()> {
        self.trigger();
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> WinResult<()> {
        self.trigger();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> WinResult<()> {
        self.trigger();
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> WinResult<()> {
        self.trigger();
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &windows::Win32::Foundation::PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

struct NotificationReg {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl NotificationReg {
    unsafe fn register(changed: Arc<AtomicBool>, wake_event: HANDLE) -> Option<Self> {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let client: IMMNotificationClient = EndpointChangeNotifier {
            changed,
            wake_event: wake_event as isize,
        }
        .into();
        if enumerator.RegisterEndpointNotificationCallback(&client).is_err() {
            return None;
        }
        Some(Self { enumerator, client })
    }
}

impl Drop for NotificationReg {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

/// Checks whether this Windows build supports `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` (`>= 20348`, Windows 11 / 21H2+).
unsafe fn os_supports_process_loopback() -> bool {
    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    let ntdll = LoadLibraryExW(crate::wide("ntdll.dll").as_ptr(), null_mut(), 0x800);
    if ntdll.is_null() {
        return true;
    }
    let Some(proc_addr) = GetProcAddress(ntdll, c"RtlGetVersion".as_ptr().cast()) else {
        return true;
    };
    let rtl_get_ver: unsafe extern "system" fn(*mut OsVersionInfoW) -> i32 = std::mem::transmute(proc_addr);
    let mut info: OsVersionInfoW = zeroed();
    info.size = std::mem::size_of::<OsVersionInfoW>() as u32;
    if rtl_get_ver(&mut info) != 0 {
        return true;
    }
    info.build >= 20_348
}

struct RtParams {
    mode: AppAudioMode,
    output_device_id: String,
    target_pid: u32,
    target_hwnd: Option<isize>,
    mic_enabled: bool,
    mic_device_id: String,
    separate_mic_wav: bool,
    noise_gate: NoiseGate,
    video_path: PathBuf,
}

fn set_label(slot: &Mutex<String>, text: String) {
    let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
    if *g != text {
        *g = text;
    }
}

fn format_route_label(mode: AppAudioMode, used_proc: bool, proc_pid: u32, has_aux: bool, mic_enabled: bool) -> String {
    match mode {
        AppAudioMode::Muted => {
            if mic_enabled {
                "Mic only".into()
            } else {
                "Muted".into()
            }
        }
        AppAudioMode::TargetAppOnly if used_proc && proc_pid != 0 => format!("App PID {proc_pid}"),
        _ if has_aux => "System + Aux".into(),
        _ => "System".into(),
    }
}

/// Handle to the running real-time MMCSS `"Pro Audio"` thread.
pub(super) struct AudioRuntimeHandle {
    start_gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
    stop: Arc<AtomicBool>,
    final_end_100ns: Arc<AtomicI64>,
    wake_event: isize,
    label: Arc<Mutex<String>>,
    join: Option<thread::JoinHandle<()>>,
}

impl AudioRuntimeHandle {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn<F>(
        cfg: &RecorderConfig,
        target_pid: u32,
        target_hwnd: Option<isize>,
        video_path: &Path,
        clock: Arc<SharedClock>,
        live: Arc<LiveAudioControls>,
        pool: Arc<AudioPacketPool>,
        send_audio: F,
    ) -> Self
    where
        F: FnMut(AudioMsg) -> bool + Send + 'static,
    {
        let start_gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let final_end_100ns = Arc::new(AtomicI64::new(-1));
        let label = Arc::new(Mutex::new(String::new()));

        let wake_raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        let wake_event = wake_raw as isize;

        let params = RtParams {
            mode: cfg.app_audio,
            output_device_id: cfg.output_device_id.clone(),
            target_pid,
            target_hwnd,
            mic_enabled: cfg.mic_enabled,
            mic_device_id: cfg.mic_device_id.clone(),
            separate_mic_wav: cfg.separate_mic_wav,
            noise_gate: cfg.noise_gate,
            video_path: video_path.to_path_buf(),
        };

        let sg_w = start_gate.clone();
        let stop_w = stop.clone();
        let final_w = final_end_100ns.clone();
        let label_w = label.clone();

        let join = thread::Builder::new()
            .name("rustdows-audio-rt".into())
            .spawn(move || unsafe {
                run_audio_rt_thread(params, wake_event, sg_w, stop_w, final_w, label_w, clock, live, pool, send_audio);
            })
            .ok();

        Self {
            start_gate,
            stop,
            final_end_100ns,
            wake_event,
            label,
            join,
        }
    }

    pub(super) fn signal_start(&self) {
        let (lock, cvar) = &*self.start_gate;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = true;
        cvar.notify_all();
        if self.wake_event != 0 {
            unsafe {
                SetEvent(self.wake_event as HANDLE);
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn active_label(&self) -> String {
        self.label.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(super) fn stop_and_flush(mut self, final_video_end_100ns: i64) {
        self.final_end_100ns.store(final_video_end_100ns, Release);
        self.stop.store(true, Release);
        {
            let (lock, cvar) = &*self.start_gate;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.1 = true;
            cvar.notify_all();
        }
        if self.wake_event != 0 {
            unsafe {
                SetEvent(self.wake_event as HANDLE);
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        if self.wake_event != 0 {
            unsafe {
                CloseHandle(self.wake_event as HANDLE);
            }
            self.wake_event = 0;
        }
    }
}

impl Drop for AudioRuntimeHandle {
    fn drop(&mut self) {
        self.stop.store(true, Release);
        {
            let (lock, cvar) = &*self.start_gate;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.1 = true;
            cvar.notify_all();
        }
        if self.wake_event != 0 {
            unsafe {
                SetEvent(self.wake_event as HANDLE);
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        if self.wake_event != 0 {
            unsafe {
                CloseHandle(self.wake_event as HANDLE);
            }
            self.wake_event = 0;
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_audio_rt_thread<F>(
    params: RtParams,
    wake_event: isize,
    start_gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
    stop: Arc<AtomicBool>,
    final_end_100ns: Arc<AtomicI64>,
    label: Arc<Mutex<String>>,
    clock: Arc<SharedClock>,
    live: Arc<LiveAudioControls>,
    pool: Arc<AudioPacketPool>,
    mut send_audio: F,
) where
    F: FnMut(AudioMsg) -> bool + Send + 'static,
{
    let _com = crate::ComGuard::mta();
    let _mmcss = MmcssGuard::enter_pro_audio();
    let endpoint_changed = Arc::new(AtomicBool::new(false));
    let _notif = (wake_event != 0)
        .then(|| NotificationReg::register(endpoint_changed.clone(), wake_event as HANDLE))
        .flatten();

    let target_spec = AppTargetSpec::from_pid_and_hwnd(params.target_pid, params.target_hwnd);
    let supports_proc_loopback = os_supports_process_loopback();
    let strict_proc_mode =
        params.mode == AppAudioMode::TargetAppOnly && target_spec.initial_pid != 0 && supports_proc_loopback;

    let mut primary_stream: Option<WasapiStream> = None;
    let mut primary_dev_id = String::new();
    let mut primary_pid = 0u32;
    let mut used_proc_loopback = false;
    let mut pending_primary: Option<PendingProcessLoopback> = None;
    let mut tried_exact_pid = false;

    let mut aux_stream: Option<WasapiStream> = None;
    let mut aux_dev_id = String::new();

    // Privacy invariant: NEVER open an `eCapture` endpoint when `mic_enabled == false`.
    let mut mic_stream: Option<WasapiStream> = None;
    let mut mic_dev_id = String::new();

    let mut wav = if params.mic_enabled && params.separate_mic_wav {
        let stem = params.video_path.file_stem().unwrap_or_default().to_string_lossy();
        let wav_path = params.video_path.with_file_name(format!("{stem}.mic.wav"));
        WavWriter::create(&wav_path)
    } else {
        None
    };

    let open_primary_render = |dev_id: &str| -> Option<(WasapiStream, String)> {
        WasapiStream::open_render_loopback_by_id(dev_id)
    };

    let start_proc_activation = |pid: u32, use_tree: bool, wake_ev: isize| -> Option<PendingProcessLoopback> {
        let target = if use_tree { resolve_audio_tree_pid(pid) } else { pid };
        PendingProcessLoopback::start(target, wake_ev)
    };

    match params.mode {
        AppAudioMode::TargetAppOnly => {
            if strict_proc_mode {
                tried_exact_pid = false;
                pending_primary = start_proc_activation(target_spec.initial_pid, true, wake_event);
            } else if let Some((s, id)) = open_primary_render(&params.output_device_id) {
                primary_dev_id = id;
                primary_stream = Some(s);
            }
        }
        AppAudioMode::FullSystem => {
            if let Some((s, id)) = open_primary_render(&params.output_device_id) {
                primary_dev_id = id;
                primary_stream = Some(s);
            }
        }
        AppAudioMode::Muted => {}
    }

    if params.mic_enabled
        && let Some((s, id)) = WasapiStream::open_mic(&params.mic_device_id)
    {
        mic_dev_id = id;
        mic_stream = Some(s);
    }

    let mut read_buf = Vec::with_capacity(8192);
    let mut primary_fifo = SourceFifo::new();
    let mut aux_fifo = SourceFifo::new();
    let mut mic_fifo = SourceFifo::new();
    let mut app_block = Vec::with_capacity(AAC_BLOCK_FRAMES * 2);
    let mut aux_block = Vec::with_capacity(AAC_BLOCK_FRAMES * 2);
    let mut mic_block = Vec::with_capacity(AAC_BLOCK_FRAMES * 2);
    let mut sep_buf = Vec::with_capacity(AAC_BLOCK_FRAMES * 4);
    let mut mic_dc = DcBlocker::default();
    let mut gate_state = GateState::default();

    let now_inst = Instant::now();
    let mut primary_retry = now_inst;
    let mut aux_retry = now_inst - Duration::from_secs(1);
    let mut mic_retry = now_inst;
    let mut last_discovery = now_inst - Duration::from_secs(1);

    // Wait for `capture()` to grab frame 0 and open the start gate while polling process loopback activation.
    loop {
        if let Some(p) = pending_primary.as_mut()
            && let Some(res) = p.poll()
        {
            let tried_pid = p.pid();
            pending_primary = None;
            match res {
                Ok(s) => {
                    primary_stream = Some(s);
                    primary_pid = tried_pid;
                    used_proc_loopback = true;
                }
                Err(()) => {
                    if !tried_exact_pid && tried_pid != target_spec.initial_pid {
                        tried_exact_pid = true;
                        pending_primary = start_proc_activation(target_spec.initial_pid, false, wake_event);
                    }
                }
            }
        }
        let (lock, cvar) = &*start_gate;
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 || g.1 || stop.load(Acquire) {
            if g.1 && !g.0 {
                if let Some(w) = wav.take() {
                    w.finish();
                }
                return;
            }
            break;
        }
        let _ = cvar.wait_timeout(g, Duration::from_millis(8));
    }

    // Flush any pre-roll buffered during D3D11/WGC/encoder startup so sample 0 aligns with video frame 0.
    for stream_opt in [&mut primary_stream, &mut aux_stream, &mut mic_stream] {
        read_buf.clear();
        if let Some(s) = stream_opt.as_mut() {
            let _ = s.read_f32(&mut read_buf);
        }
    }
    read_buf.clear();
    primary_fifo.clear();
    aux_fifo.clear();
    mic_fifo.clear();
    mic_dc.reset();

    set_label(
        &label,
        format_route_label(params.mode, used_proc_loopback, primary_pid, aux_stream.is_some(), params.mic_enabled),
    );

    let mut written = 0i64;
    let use_app = params.mode != AppAudioMode::Muted;
    let use_mic = params.mic_enabled;

    let mut channel_open = true;
    while !stop.load(Acquire) && channel_open {
        let mut handles = [null_mut(); 4];
        let mut hcount = 0u32;
        if wake_event != 0 {
            handles[hcount as usize] = wake_event as HANDLE;
            hcount += 1;
        }
        if let Some(s) = primary_stream.as_ref()
            && let Some(ev) = s.event_handle()
        {
            handles[hcount as usize] = ev;
            hcount += 1;
        }
        if let Some(s) = aux_stream.as_ref()
            && let Some(ev) = s.event_handle()
        {
            handles[hcount as usize] = ev;
            hcount += 1;
        }
        if let Some(s) = mic_stream.as_ref()
            && let Some(ev) = s.event_handle()
        {
            handles[hcount as usize] = ev;
            hcount += 1;
        }
        if hcount > 0 {
            WaitForMultipleObjects(hcount, handles.as_ptr(), 0, 5);
        } else {
            thread::sleep(Duration::from_millis(4));
        }

        if stop.load(Acquire) {
            break;
        }

        // Complete any in-flight async process loopback activation without blocking the RT thread.
        if let Some(p) = pending_primary.as_mut()
            && let Some(res) = p.poll()
        {
            let tried_pid = p.pid();
            pending_primary = None;
            match res {
                Ok(s) => {
                    primary_stream = Some(s);
                    primary_pid = tried_pid;
                    used_proc_loopback = true;
                    set_label(
                        &label,
                        format_route_label(params.mode, used_proc_loopback, primary_pid, false, params.mic_enabled),
                    );
                }
                Err(()) => {
                    if !tried_exact_pid && tried_pid != target_spec.initial_pid {
                        tried_exact_pid = true;
                        pending_primary = start_proc_activation(target_spec.initial_pid, false, wake_event);
                    } else {
                        primary_retry = Instant::now();
                    }
                }
            }
        }

        let dev_changed = endpoint_changed.swap(false, AcqRel);
        if dev_changed {
            // 0 ms default-output / default-mic hot-swap detection.
            let using_default_render = params.mode == AppAudioMode::FullSystem
                || (params.mode == AppAudioMode::TargetAppOnly && !strict_proc_mode);
            if using_default_render && params.output_device_id.is_empty()
                && let Some(cur_id) = rustdows_common::audio::default_device(false)
                    .and_then(|d| rustdows_common::audio::dev_id(&d))
                && !cur_id.is_empty()
                && cur_id != primary_dev_id
            {
                primary_stream = None;
                primary_retry = Instant::now() - Duration::from_secs(2);
            }
            if params.mic_enabled && params.mic_device_id.is_empty()
                && let Some(cur_id) = rustdows_common::audio::default_device(true)
                    .and_then(|d| rustdows_common::audio::dev_id(&d))
                && !cur_id.is_empty()
                && cur_id != mic_dev_id
            {
                mic_stream = None;
                mic_retry = Instant::now() - Duration::from_secs(2);
            }
            last_discovery = Instant::now() - Duration::from_secs(2);
        }

        // Dynamic session discovery: launcher->game PID handoff & Smart Auto multi-output capture.
        if use_app && last_discovery.elapsed() >= Duration::from_millis(750) {
            last_discovery = Instant::now();
            let sessions = list_active_audio_sessions();
            if strict_proc_mode {
                let fg_hint = foreground_app_audio_hint();
                let current_active = primary_pid != 0 && sessions.iter().any(|(_, pid, _)| *pid == primary_pid);
                if !current_active
                    && pending_primary.is_none()
                    && let Some(new_pid) = match_spawned_game_pid(&target_spec, &sessions, fg_hint)
                    && new_pid != primary_pid
                {
                    tried_exact_pid = true;
                    pending_primary = start_proc_activation(new_pid, true, wake_event);
                }
            } else if params.output_device_id.is_empty() && !primary_dev_id.is_empty() {
                let comm_id = comm_default_render_id();
                let mut ep_set = HashSet::new();
                let mut ep_ids = Vec::new();
                for (eid, _, _) in &sessions {
                    if !eid.is_empty() && ep_set.insert(eid.clone()) {
                        ep_ids.push(eid.clone());
                    }
                }
                let wanted_aux = pick_secondary_loopback_id(
                    &params.output_device_id,
                    &primary_dev_id,
                    comm_id.as_deref(),
                    &ep_ids,
                );
                match wanted_aux {
                    Some(id) if id != aux_dev_id || aux_stream.is_none() => {
                        if aux_retry.elapsed() >= Duration::from_millis(500) {
                            aux_retry = Instant::now();
                            if let Some((s, actual_id)) = WasapiStream::open_render_loopback_by_id(&id) {
                                aux_dev_id = actual_id;
                                aux_stream = Some(s);
                                aux_fifo.clear();
                                set_label(
                                    &label,
                                    format_route_label(params.mode, false, 0, true, params.mic_enabled),
                                );
                            }
                        }
                    }
                    None if aux_stream.is_some() => {
                        aux_stream = None;
                        aux_dev_id.clear();
                        set_label(
                            &label,
                            format_route_label(params.mode, false, 0, false, params.mic_enabled),
                        );
                    }
                    _ => {}
                }
            }
        }

        let paused = clock.is_paused();
        let now_100ns = clock.sample_now_100ns(paused);

        if use_app {
            read_buf.clear();
            if primary_stream.as_mut().is_some_and(|s| !s.read_f32(&mut read_buf)) {
                primary_stream = None;
                primary_retry = Instant::now() - Duration::from_secs(1);
            }
            if !paused && !read_buf.is_empty() {
                primary_fifo.push_loopback_anchored(&read_buf, JITTER_CUSHION_FRAMES as usize);
            }
            if aux_stream.is_some() {
                read_buf.clear();
                if aux_stream.as_mut().is_some_and(|s| !s.read_f32(&mut read_buf)) {
                    aux_stream = None;
                    aux_dev_id.clear();
                    aux_retry = Instant::now() - Duration::from_secs(1);
                }
                if !paused && !read_buf.is_empty() {
                    aux_fifo.push_loopback_anchored(&read_buf, JITTER_CUSHION_FRAMES as usize);
                }
            }
            if primary_stream.is_none() && pending_primary.is_none() && primary_retry.elapsed() >= Duration::from_millis(500) {
                primary_retry = Instant::now();
                if strict_proc_mode {
                    let retry_pid = if primary_pid != 0 { primary_pid } else { target_spec.initial_pid };
                    pending_primary = start_proc_activation(retry_pid, false, wake_event);
                } else if let Some((s, id)) = open_primary_render(&params.output_device_id) {
                    primary_dev_id = id;
                    primary_stream = Some(s);
                    set_label(
                        &label,
                        format_route_label(params.mode, false, 0, aux_stream.is_some(), params.mic_enabled),
                    );
                }
            }
        }

        if use_mic {
            read_buf.clear();
            if mic_stream.as_mut().is_some_and(|s| !s.read_f32(&mut read_buf)) {
                mic_stream = None;
                mic_retry = Instant::now() - Duration::from_secs(1);
            }
            if !paused && !read_buf.is_empty() {
                mic_dc.process_stereo(&mut read_buf);
                mic_fifo.push_stereo(&read_buf);
            }
            if mic_stream.is_none() && mic_retry.elapsed() >= Duration::from_millis(500) {
                mic_retry = Instant::now();
                if let Some((s, id)) = WasapiStream::open_mic(&params.mic_device_id) {
                    mic_dev_id = id;
                    mic_stream = Some(s);
                }
            }
        }

        if paused {
            primary_fifo.clear();
            aux_fifo.clear();
            mic_fifo.clear();
            live.app_peak_vu.store(0, Relaxed);
            live.mic_peak_vu.store(0, Relaxed);
            continue;
        }

        channel_open = emit_rt_blocks(
            &mut primary_fifo,
            &mut aux_fifo,
            &mut mic_fifo,
            use_app,
            aux_stream.is_some(),
            use_mic,
            now_100ns,
            false,
            params.noise_gate,
            &mut gate_state,
            &mut app_block,
            &mut aux_block,
            &mut mic_block,
            &mut sep_buf,
            wav.as_mut(),
            &live,
            &pool,
            &mut written,
            &mut send_audio,
        );
    }

    if channel_open {
        let final_req = final_end_100ns.load(Acquire);
        let final_end = if final_req >= 0 {
            final_req.max(clock.latest_100ns())
        } else {
            clock.sample_now_100ns(false)
        };
        let _ = emit_rt_blocks(
            &mut primary_fifo,
            &mut aux_fifo,
            &mut mic_fifo,
            use_app,
            aux_stream.is_some(),
            use_mic,
            final_end,
            true,
            params.noise_gate,
            &mut gate_state,
            &mut app_block,
            &mut aux_block,
            &mut mic_block,
            &mut sep_buf,
            wav.as_mut(),
            &live,
            &pool,
            &mut written,
            &mut send_audio,
        );
    }

    if let Some(w) = wav.take() {
        w.finish();
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_rt_blocks<F>(
    primary_fifo: &mut SourceFifo,
    aux_fifo: &mut SourceFifo,
    mic_fifo: &mut SourceFifo,
    use_app: bool,
    has_aux_stream: bool,
    use_mic: bool,
    now_100ns: i64,
    final_flush: bool,
    noise_gate: NoiseGate,
    gate_state: &mut GateState,
    app_block: &mut Vec<f32>,
    aux_block: &mut Vec<f32>,
    mic_block: &mut Vec<f32>,
    sep_buf: &mut Vec<u8>,
    mut wav: Option<&mut WavWriter>,
    live: &LiveAudioControls,
    pool: &AudioPacketPool,
    written: &mut i64,
    send_audio: &mut F,
) -> bool
where
    F: FnMut(AudioMsg) -> bool,
{
    let app_gain = if live.app_muted.load(Relaxed) {
        0.0
    } else {
        live.app_gain_pct.load(Relaxed) as f32 / 100.0
    };
    let mic_gain = live.mic_gain_pct.load(Relaxed) as f32 / 100.0;
    let mic_muted = live.mic_muted.load(Relaxed);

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
            primary_fifo.pull_frames(block_frames, app_block);
            if has_aux_stream || aux_fifo.frames() > 0 {
                aux_fifo.pull_frames(block_frames, aux_block);
            } else {
                aux_block.clear();
            }
        } else {
            app_block.clear();
            app_block.resize(block_frames * 2, 0.0);
            aux_block.clear();
        }
        if use_mic {
            mic_fifo.pull_frames(block_frames, mic_block);
        } else {
            mic_block.clear();
            mic_block.resize(block_frames * 2, 0.0);
        }
        sep_buf.clear();
        let mut out_pcm = pool.take(block_frames * 4);
        let sep_opt = wav.is_some().then_some(&mut *sep_buf);
        let (ap, mp) = mix_to_pcm16_with_aux(
            app_block,
            aux_block,
            mic_block,
            app_gain,
            mic_gain,
            mic_muted,
            noise_gate,
            gate_state,
            &mut out_pcm,
            sep_opt,
        );
        let ap_vu = (ap * 1000.0).round() as u32;
        let mp_vu = (mp * 1000.0).round() as u32;
        let prev_a = live.app_peak_vu.load(Relaxed);
        let prev_m = live.mic_peak_vu.load(Relaxed);
        live.app_peak_vu.store(ap_vu.max(prev_a.saturating_sub(65)), Relaxed);
        live.mic_peak_vu.store(mp_vu.max(prev_m.saturating_sub(65)), Relaxed);
        if let Some(w) = wav.as_deref_mut()
            && !sep_buf.is_empty()
        {
            w.write_pcm(sep_buf);
        }
        let from = *written;
        if !send_audio(AudioMsg { pcm: out_pcm, from }) {
            return false;
        }
        *written += block_frames as i64;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_audio_thread_survives_250ms_video_stall_and_reuses_pool() {
        let mut cfg = RecorderConfig::default();
        cfg.app_audio = AppAudioMode::FullSystem;
        cfg.mic_enabled = false;
        cfg.separate_mic_wav = false;

        let clock = Arc::new(SharedClock::new());
        let live = Arc::new(LiveAudioControls::from_cfg(&cfg));
        let pool = Arc::new(AudioPacketPool::new(POOL_INITIAL));
        let pool_cb = pool.clone();

        let received_blocks = Arc::new(AtomicUsize::new(0));
        let received_frames = Arc::new(AtomicI64::new(0));
        let rb = received_blocks.clone();
        let rf = received_frames.clone();
        let prev_end = Arc::new(AtomicI64::new(0));
        let pe = prev_end.clone();
        let gap_seen = Arc::new(AtomicBool::new(false));
        let gs = gap_seen.clone();

        let temp_mp4 = std::env::temp_dir().join("rustdows-rt-stall-test.mp4");
        let rt = AudioRuntimeHandle::spawn(
            &cfg,
            0,
            None,
            &temp_mp4,
            clock.clone(),
            live,
            pool.clone(),
            move |msg| {
                let n_frames = (msg.pcm.len() / 4) as i64;
                if msg.from != pe.load(Relaxed) {
                    gs.store(true, Relaxed);
                }
                pe.store(msg.from + n_frames, Relaxed);
                rf.fetch_add(n_frames, Relaxed);
                rb.fetch_add(1, Relaxed);
                pool_cb.recycle(msg.pcm);
                true
            },
        );
        rt.signal_start();
        // Simulate a complete 250 ms video thread stall (e.g. Exclusive Fullscreen Alt+Tab / DXGI ACCESS_LOST).
        thread::sleep(Duration::from_millis(250));
        let final_now = clock.sample_now_100ns(false);
        rt.stop_and_flush(final_now);

        let blocks = received_blocks.load(Relaxed);
        let frames = received_frames.load(Relaxed);
        assert!(blocks >= 9, "expected >= 9 continuous 1024-frame blocks during 250ms stall, got {blocks}");
        assert!(!gap_seen.load(Relaxed), "audio timeline had gaps or overlaps during video stall");
        let expected_frames = (final_now as i128 * HZ as i128 / 10_000_000) as i64;
        assert!((frames - expected_frames).abs() <= 48, "frames={frames} drifted from clock={expected_frames}");
        assert!(pool.reused_count() >= blocks, "expected zero-alloc pool reuse >= {blocks}, got {}", pool.reused_count());
        assert!(pool.free_len() <= POOL_MAX);
    }
}
