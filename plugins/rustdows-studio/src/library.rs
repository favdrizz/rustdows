//! Built-in Recordings Library (`Kliplerim`), fast single-frame Media Foundation thumbnailer,
//! Discord/WhatsApp `CF_HDROP` clipboard copy, companion `.mic.wav`-aware rename/recycle,
//! and drive free-space duration estimator.

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    mem::{size_of, zeroed},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::SystemTime,
};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::StructuredStorage::PROPVARIANT,
    },
    core::{GUID, HRESULT, Interface, PCWSTR},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        LibraryLoader::{GetProcAddress, LoadLibraryExW},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
    UI::{
        Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW},
        WindowsAndMessaging::{PostMessageW, WM_APP},
    },
};

pub(crate) const THUMB_READY_MSG: u32 = WM_APP + 11;
pub(crate) const THUMB_W: usize = 160;
pub(crate) const THUMB_H: usize = 90;
const CF_HDROP: u32 = 15;
const MAX_LIBRARY_ITEMS: usize = 60;

#[derive(Clone, Debug)]
pub(crate) struct ClipMeta {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_secs: u64,
    pub codec_label: &'static str,
    pub thumb_bgra: Vec<u8>,
}

#[derive(Clone, Debug)]
pub(crate) enum ClipMetaState {
    Pending,
    Ready(Arc<ClipMeta>),
    Failed,
}

#[derive(Clone, Debug)]
pub(crate) struct ClipEntry {
    pub path: PathBuf,
    pub stem: String,
    pub size_bytes: u64,
    pub modified_label: String,
    pub modified_sort: u64,
    pub has_mic_wav: bool,
    pub is_active_recording: bool,
    pub meta: ClipMetaState,
}

pub(crate) fn companion_mic_wav(mp4_path: &Path) -> PathBuf {
    let stem = mp4_path.file_stem().unwrap_or_default().to_string_lossy();
    mp4_path.with_file_name(format!("{stem}.mic.wav"))
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

pub(crate) fn format_duration_remaining(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs / 60) % 60;
    let hu = t!("ч", "h", tr: "sa", tw: "時");
    let mu = t!("мин", "m", tr: "dk", tw: "分");
    if h >= 10 {
        format!("{h} {hu}")
    } else if h > 0 {
        format!("{h} {hu} {m} {mu}")
    } else {
        format!("{} {mu}", m.max(1))
    }
}

fn system_time_label(t: SystemTime) -> (u64, String) {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    // Convert UTC epoch to a compact local-style YYYY-MM-DD HH:MM using Win32 FILETIME + FileTimeToLocalFileTime.
    unsafe {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        let ft_val = secs.saturating_add(11_644_473_600).saturating_mul(10_000_000);
        let ft = FILETIME { dwLowDateTime: ft_val as u32, dwHighDateTime: (ft_val >> 32) as u32 };
        let mut lft: FILETIME = zeroed();
        let mut st: SYSTEMTIME = zeroed();
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FileTimeToLocalFileTime(lp_file_time: *const FILETIME, lp_local_file_time: *mut FILETIME) -> i32;
            fn FileTimeToSystemTime(lp_file_time: *const FILETIME, lp_system_time: *mut SYSTEMTIME) -> i32;
        }
        if FileTimeToLocalFileTime(&ft, &mut lft) != 0 && FileTimeToSystemTime(&lft, &mut st) != 0 {
            return (secs, format!("{:02}.{:02}.{:04}  {:02}:{:02}", st.wDay, st.wMonth, st.wYear, st.wHour, st.wMinute));
        }
    }
    (secs, String::new())
}

pub(crate) fn scan_recordings_dir(dir: &Path, active_path: Option<&Path>) -> Vec<ClipEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let p = item.path();
        let is_mp4 = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
        if !is_mp4 {
            continue;
        }
        let Ok(md) = item.metadata() else { continue };
        if !md.is_file() {
            continue;
        }
        let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let (modified_sort, modified_label) = md.modified().map(system_time_label).unwrap_or((0, String::new()));
        let is_active = active_path.is_some_and(|a| a.eq_ignore_ascii_case_win(&p));
        let has_mic_wav = companion_mic_wav(&p).is_file();
        entries.push(ClipEntry {
            path: p,
            stem,
            size_bytes: md.len(),
            modified_label,
            modified_sort,
            has_mic_wav,
            is_active_recording: is_active,
            meta: if is_active { ClipMetaState::Pending } else { ClipMetaState::Pending },
        });
    }
    entries.sort_by(|a, b| b.modified_sort.cmp(&a.modified_sort).then_with(|| b.stem.cmp(&a.stem)));
    entries.truncate(MAX_LIBRARY_ITEMS);
    entries
}

trait PathEqWin {
    fn eq_ignore_ascii_case_win(&self, other: &Path) -> bool;
}

impl PathEqWin for Path {
    fn eq_ignore_ascii_case_win(&self, other: &Path) -> bool {
        self.to_string_lossy().eq_ignore_ascii_case(&other.to_string_lossy())
    }
}

/// Returns `(free_bytes, est_seconds_at_bitrate)` for the drive containing `dir` (or its closest existing ancestor).
pub(crate) fn disk_capacity_estimate(dir: &Path, bitrate_bps: u32) -> Option<(u64, u64)> {
    let mut cur = dir;
    while !cur.exists() {
        cur = cur.parent()?;
    }
    let w = crate::wide(&cur.to_string_lossy());
    let mut free_avail = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free_avail, null_mut(), null_mut()) };
    if ok == 0 {
        return None;
    }
    let est_secs = if bitrate_bps > 0 {
        free_avail.saturating_mul(8) / bitrate_bps as u64
    } else {
        0
    };
    Some((free_avail, est_secs))
}

#[repr(C)]
struct DropFiles {
    p_files: u32,
    pt_x: i32,
    pt_y: i32,
    f_nc: i32,
    f_wide: i32,
}

/// Builds a Win32 `CF_HDROP` payload (`DROPFILES` + UTF-16LE path + double null terminator)
/// so Discord, WhatsApp, Telegram, and Explorer accept direct `Ctrl+V` file paste.
pub(crate) fn build_cf_hdrop_payload(path: &Path) -> Vec<u8> {
    let header_len = size_of::<DropFiles>();
    let utf16: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0, 0]).collect();
    let mut out = Vec::with_capacity(header_len + utf16.len() * 2);
    let hdr = DropFiles {
        p_files: header_len as u32,
        pt_x: 0,
        pt_y: 0,
        f_nc: 0,
        f_wide: 1,
    };
    let hdr_bytes = unsafe { std::slice::from_raw_parts((&hdr as *const DropFiles).cast::<u8>(), header_len) };
    out.extend_from_slice(hdr_bytes);
    for unit in utf16 {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

pub(crate) unsafe fn copy_file_to_clipboard(owner: HWND, path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let payload = build_cf_hdrop_payload(path);
    let hmem = GlobalAlloc(GMEM_MOVEABLE, payload.len());
    if hmem.is_null() {
        return false;
    }
    let dst = GlobalLock(hmem) as *mut u8;
    if dst.is_null() {
        GlobalFree(hmem);
        return false;
    }
    std::ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len());
    GlobalUnlock(hmem);

    let mut opened = false;
    for _ in 0..4 {
        if OpenClipboard(owner) != 0 {
            opened = true;
            break;
        }
        thread::sleep(std::time::Duration::from_millis(12));
    }
    if !opened {
        GlobalFree(hmem);
        return false;
    }
    EmptyClipboard();
    let set = SetClipboardData(CF_HDROP, hmem);
    CloseClipboard();
    if set.is_null() {
        GlobalFree(hmem);
        return false;
    }
    // Ownership transferred to the Windows clipboard — NEVER GlobalFree on success.
    true
}

/// Validates and trims a new clip filename stem (rejects path separators, reserved chars, empty/dot names).
pub(crate) fn sanitize_clip_stem(input: &str) -> Option<String> {
    let mut s = input.trim().to_string();
    if s.to_ascii_lowercase().ends_with(".mp4") {
        s.truncate(s.len() - 4);
    }
    let s = s
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control())
        .collect::<String>();
    let s = s.trim().trim_end_matches('.').trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    Some(s.chars().take(120).collect())
}

/// Renames an `.mp4` clip and its companion `.mic.wav` sidecar atomically (refusing to overwrite existing files).
pub(crate) fn rename_clip_pair(mp4_path: &Path, new_stem: &str) -> Result<PathBuf, String> {
    let clean = sanitize_clip_stem(new_stem).ok_or_else(|| "Geçersiz dosya adı".to_string())?;
    let target_mp4 = mp4_path.with_file_name(format!("{clean}.mp4"));
    if target_mp4.eq_ignore_ascii_case_win(mp4_path) {
        return Ok(mp4_path.to_path_buf());
    }
    if target_mp4.exists() {
        return Err("Bu isimde başka bir kayıt zaten var".to_string());
    }
    let old_wav = companion_mic_wav(mp4_path);
    let new_wav = companion_mic_wav(&target_mp4);
    if old_wav.is_file() && new_wav.exists() {
        return Err("Hedef .mic.wav dosyası zaten var".to_string());
    }
    std::fs::rename(mp4_path, &target_mp4).map_err(|e| e.to_string())?;
    if old_wav.is_file() {
        if let Err(e) = std::fs::rename(&old_wav, &new_wav) {
            let _ = std::fs::rename(&target_mp4, mp4_path);
            return Err(e.to_string());
        }
    }
    Ok(target_mp4)
}

/// Moves an `.mp4` clip (and companion `.mic.wav` if present) to the Windows Recycle Bin.
pub(crate) unsafe fn recycle_clip_pair(mp4_path: &Path) -> bool {
    let mut wide_list: Vec<u16> = Vec::new();
    let push_path = |buf: &mut Vec<u16>, p: &Path| {
        buf.extend(p.to_string_lossy().encode_utf16());
        buf.push(0);
    };
    if mp4_path.exists() {
        push_path(&mut wide_list, mp4_path);
    }
    let wav = companion_mic_wav(mp4_path);
    if wav.exists() {
        push_path(&mut wide_list, &wav);
    }
    if wide_list.is_empty() {
        return false;
    }
    wide_list.push(0); // double null terminator

    let mut op: SHFILEOPSTRUCTW = zeroed();
    op.wFunc = FO_DELETE;
    op.pFrom = wide_list.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;
    SHFileOperationW(&mut op) == 0 && op.fAnyOperationsAborted == 0
}

#[repr(C)]
struct RawPropVar {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: u64,
    pad: u64,
}

fn prop_i64(v: i64) -> PROPVARIANT {
    debug_assert_eq!(size_of::<RawPropVar>(), size_of::<PROPVARIANT>());
    let raw = RawPropVar { vt: 20 /* VT_I8 */, r1: 0, r2: 0, r3: 0, val: v as u64, pad: 0 };
    unsafe { std::mem::transmute_copy(&raw) }
}

fn prop_to_u64(p: &PROPVARIANT) -> Option<u64> {
    if size_of::<RawPropVar>() != size_of::<PROPVARIANT>() {
        return None;
    }
    let raw: RawPropVar = unsafe { std::mem::transmute_copy(p) };
    match raw.vt {
        20 | 21 => Some(raw.val), // VT_I8 / VT_UI8
        _ => None,
    }
}

fn downscale_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut dst = vec![0u8; dw * dh * 4];
    if sw == 0 || sh == 0 || src.len() < sw * sh * 4 {
        return dst;
    }
    for dy in 0..dh {
        let sy0 = dy * sh / dh;
        let sy1 = ((dy + 1) * sh / dh).max(sy0 + 1).min(sh);
        for dx in 0..dw {
            let sx0 = dx * sw / dw;
            let sx1 = ((dx + 1) * sw / dw).max(sx0 + 1).min(sw);
            let mut sb = 0u32;
            let mut sg = 0u32;
            let mut sr = 0u32;
            let mut cnt = 0u32;
            let step_y = ((sy1 - sy0) / 3).max(1);
            let step_x = ((sx1 - sx0) / 3).max(1);
            let mut sy = sy0;
            while sy < sy1 {
                let mut sx = sx0;
                while sx < sx1 {
                    let si = (sy * sw + sx) * 4;
                    sb += src[si] as u32;
                    sg += src[si + 1] as u32;
                    sr += src[si + 2] as u32;
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let di = (dy * dw + dx) * 4;
            if cnt > 0 {
                dst[di] = (sb / cnt) as u8;
                dst[di + 1] = (sg / cnt) as u8;
                dst[di + 2] = (sr / cnt) as u8;
            }
            dst[di + 3] = 255;
        }
    }
    dst
}

/// Fast single-frame Media Foundation probe: extracts resolution, FPS, duration, codec label,
/// and a `160×90` BGRA thumbnail without scanning the entire MP4 file.
pub(crate) fn probe_clip_fast(path: &Path) -> Result<ClipMeta, String> {
    let md = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !md.is_file() || md.len() < 1024 {
        return Err("Dosya boş veya eksik".into());
    }
    unsafe {
        let _com = crate::ComGuard::mta();
        let dll = |name: &str| LoadLibraryExW(crate::wide(name).as_ptr(), null_mut(), 0x800);
        let plat = dll("mfplat.dll");
        let rw = dll("mfreadwrite.dll");
        if plat.is_null() || rw.is_null() {
            return Err("Media Foundation yok".into());
        }
        let startup: unsafe extern "system" fn(u32, u32) -> HRESULT =
            std::mem::transmute(GetProcAddress(plat, c"MFStartup".as_ptr().cast()).ok_or("MFStartup")?);
        let shutdown: unsafe extern "system" fn() -> HRESULT =
            std::mem::transmute(GetProcAddress(plat, c"MFShutdown".as_ptr().cast()).ok_or("MFShutdown")?);
        let create_attrs: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT =
            std::mem::transmute(GetProcAddress(plat, c"MFCreateAttributes".as_ptr().cast()).ok_or("MFCreateAttributes")?);
        let create_mt: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT =
            std::mem::transmute(GetProcAddress(plat, c"MFCreateMediaType".as_ptr().cast()).ok_or("MFCreateMediaType")?);
        let open_reader: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(GetProcAddress(rw, c"MFCreateSourceReaderFromURL".as_ptr().cast()).ok_or("MFCreateSourceReaderFromURL")?);

        if startup(MF_VERSION, MFSTARTUP_NOSOCKET).is_err() {
            return Err("MFStartup failed".into());
        }
        struct MfGuard(unsafe extern "system" fn() -> HRESULT);
        impl Drop for MfGuard {
            fn drop(&mut self) {
                let _ = unsafe { (self.0)() };
            }
        }
        let _mf_guard = MfGuard(shutdown);

        let mut ap = null_mut();
        create_attrs(&mut ap, 1).ok().map_err(|e| e.message())?;
        let attrs = IMFAttributes::from_raw(ap);
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);

        let url = crate::wide(&path.to_string_lossy());
        let mut rp = null_mut();
        open_reader(PCWSTR(url.as_ptr()), attrs.as_raw(), &mut rp).ok().map_err(|e| e.message())?;
        let reader = IMFSourceReader::from_raw(rp);

        const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        const MEDIA_SRC: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

        let dur_100ns = reader
            .GetPresentationAttribute(MEDIA_SRC, &MF_PD_DURATION)
            .ok()
            .and_then(|v| prop_to_u64(&v))
            .unwrap_or(0);
        let duration_secs = dur_100ns / 10_000_000;

        let native = reader.GetNativeMediaType(VIDEO, 0).map_err(|e| e.message())?;
        let sub = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
        let codec_label = if sub == MFVideoFormat_HEVC { "HEVC" } else if sub == MFVideoFormat_H264 { "H.264" } else { "MP4" };
        let wh = native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        let width = (wh >> 32) as u32;
        let height = wh as u32;
        let fr = native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let f_num = (fr >> 32) as u64;
        let f_den = (fr as u32).max(1) as u64;
        let fps = if f_num > 0 { ((f_num + f_den / 2) / f_den) as u32 } else { 0 };

        let mut mt_p = null_mut();
        create_mt(&mut mt_p).ok().map_err(|e| e.message())?;
        let mt = IMFMediaType::from_raw(mt_p);
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.message())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| e.message())?;
        reader.SetCurrentMediaType(VIDEO, None, &mt).map_err(|e| e.message())?;

        let out_mt = reader.GetCurrentMediaType(VIDEO).map_err(|e| e.message())?;
        let owh = out_mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(wh);
        let ow = ((owh >> 32) as usize).max(2);
        let oh = (owh as u32 as usize).max(2);

        if dur_100ns > 2_000_000 {
            let seek = ((dur_100ns / 4).min(5_000_000)) as i64;
            let _ = reader.SetCurrentPosition(&GUID::zeroed(), &prop_i64(seek));
        }

        let mut thumb = vec![0u8; THUMB_W * THUMB_H * 4];
        let mut got_thumb = false;
        for _ in 0..8 {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            if reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)).is_err() {
                break;
            }
            if let Some(s) = sample {
                if let Ok(b) = s.ConvertToContiguousBuffer() {
                    let (mut p, mut n) = (null_mut(), 0u32);
                    if b.Lock(&mut p, None, Some(&mut n)).is_ok() {
                        let raw = std::slice::from_raw_parts(p, n as usize);
                        let up_w = ow.next_multiple_of(16);
                        let up_h = oh.next_multiple_of(16);
                        if raw.len() == up_w * up_h * 4 && (up_w != ow || up_h != oh) {
                            let mut tight = Vec::with_capacity(ow * oh * 4);
                            for row in raw.chunks(up_w * 4).take(oh) {
                                tight.extend_from_slice(&row[..ow * 4]);
                            }
                            thumb = downscale_bgra(&tight, ow, oh, THUMB_W, THUMB_H);
                            got_thumb = true;
                        } else if raw.len() >= ow * oh * 4 {
                            thumb = downscale_bgra(&raw[..ow * oh * 4], ow, oh, THUMB_W, THUMB_H);
                            got_thumb = true;
                        }
                        let _ = b.Unlock();
                    }
                }
                if got_thumb {
                    break;
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        if !got_thumb && width == 0 {
            return Err("Video karesi okunamadı".into());
        }
        Ok(ClipMeta { width, height, fps, duration_secs, codec_label, thumb_bgra: thumb })
    }
}

type CacheKey = (String, u64);

struct ThumbShared {
    cache: HashMap<CacheKey, Option<Arc<ClipMeta>>>,
    queued: HashSet<CacheKey>,
    queue: Vec<(CacheKey, PathBuf)>,
    notify_hwnd: isize,
    stop: bool,
}

/// Non-blocking background thumbnail & metadata cache keyed by `(path, size_bytes)`.
pub(crate) struct ThumbCache {
    shared: Arc<(Mutex<ThumbShared>, Condvar)>,
}

impl ThumbCache {
    pub(crate) fn new(notify_hwnd: isize) -> Self {
        let shared = Arc::new((
            Mutex::new(ThumbShared {
                cache: HashMap::new(),
                queued: HashSet::new(),
                queue: Vec::new(),
                notify_hwnd,
                stop: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        thread::spawn(move || {
            loop {
                let job = {
                    let (lock, cv) = &*worker_shared;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while g.queue.is_empty() && !g.stop {
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    if g.stop {
                        break;
                    }
                    g.queue.pop()
                };
                let Some((key, path)) = job else { continue };
                let res = probe_clip_fast(&path).ok().map(Arc::new);
                let hwnd = {
                    let (lock, _) = &*worker_shared;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    g.queued.remove(&key);
                    g.cache.insert(key, res);
                    g.notify_hwnd
                };
                if hwnd != 0 {
                    unsafe { PostMessageW(hwnd as HWND, THUMB_READY_MSG, 0, 0) };
                }
            }
        });
        Self { shared }
    }

    pub(crate) fn set_hwnd(&self, hwnd: isize) {
        let (lock, _) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.notify_hwnd = hwnd;
        }
    }

    pub(crate) fn get_or_request(&self, path: &Path, size_bytes: u64, active: bool) -> ClipMetaState {
        if active {
            return ClipMetaState::Pending;
        }
        let key = (path.to_string_lossy().to_ascii_lowercase(), size_bytes);
        let (lock, cv) = &*self.shared;
        let Ok(mut g) = lock.lock() else { return ClipMetaState::Pending };
        if let Some(entry) = g.cache.get(&key) {
            return match entry {
                Some(m) => ClipMetaState::Ready(m.clone()),
                None => ClipMetaState::Failed,
            };
        }
        if g.queued.insert(key.clone()) {
            g.queue.insert(0, (key, path.to_path_buf()));
            cv.notify_one();
        }
        ClipMetaState::Pending
    }

    pub(crate) fn invalidate_path(&self, path: &Path) {
        let prefix = path.to_string_lossy().to_ascii_lowercase();
        let (lock, _) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.cache.retain(|(p, _), _| p != &prefix);
        }
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.stop = true;
            g.notify_hwnd = 0;
            cv.notify_all();
        }
    }
}

#[allow(dead_code)]
fn _unused_null_ref() {
    let _ = null::<u8>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cf_hdrop_payload_encodes_utf16_turkish_path_with_double_null() {
        let p = Path::new(r"C:\Users\favdr\Videos\Kayıt Şöleni 120FPS.mp4");
        let buf = build_cf_hdrop_payload(p);
        assert!(buf.len() >= 24);
        assert_eq!(u32::from_le_bytes(buf[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(buf[16..20].try_into().unwrap()), 1); // fWide = 1
        let tail_u16: Vec<u16> = buf[20..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(&tail_u16[tail_u16.len() - 2..], &[0, 0]);
        let decoded = String::from_utf16(&tail_u16[..tail_u16.len() - 2]).unwrap();
        assert_eq!(decoded, p.to_string_lossy());
    }

    #[test]
    fn sanitize_and_rename_clip_pair_moves_mp4_and_companion_mic_wav() {
        assert_eq!(sanitize_clip_stem("  Yeni: Klip/Adı?.mp4  ").as_deref(), Some("Yeni KlipAdı"));
        assert_eq!(sanitize_clip_stem("   ***   "), None);
        assert_eq!(sanitize_clip_stem(".."), None);

        let dir = std::env::temp_dir().join(format!("rustdows-studio-libtest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("old.mp4");
        let wav = dir.join("old.mic.wav");
        std::fs::write(&mp4, b"mp4data").unwrap();
        std::fs::write(&wav, b"wavdata").unwrap();

        let renamed = rename_clip_pair(&mp4, "Klip ğşİçöü").unwrap();
        assert_eq!(renamed, dir.join("Klip ğşİçöü.mp4"));
        assert!(renamed.is_file());
        assert!(dir.join("Klip ğşİçöü.mic.wav").is_file());
        assert!(!mp4.exists());
        assert!(!wav.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_capacity_estimate_computes_remaining_seconds_from_bitrate() {
        let dir = std::env::temp_dir();
        let (free_bytes, est_secs) = disk_capacity_estimate(&dir, 80_000_000).expect("free disk");
        assert!(free_bytes > 0);
        assert_eq!(est_secs, free_bytes.saturating_mul(8) / 80_000_000);
    }

    #[test]
    fn corrupt_mp4_probe_returns_err_gracefully_without_panicking() {
        let path = std::env::temp_dir().join(format!("rustdows-studio-corrupt-{}.mp4", std::process::id()));
        std::fs::write(&path, b"not a valid mp4").unwrap();
        assert!(probe_clip_fast(&path).is_err());
        let larger = vec![0xAAu8; 4096];
        std::fs::write(&path, larger).unwrap();
        assert!(probe_clip_fast(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
