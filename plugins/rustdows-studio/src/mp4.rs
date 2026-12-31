//! Screen recording: universal vendor-agnostic MP4 writer (Hardware HEVC Main / H.264 High Level 5.2 across
//! NVIDIA, AMD AMF, Intel QuickSync, Qualcomm + automatic CPU H.264 software fallback, adaptive VBR via ICodecAPI,
//! BT.709, and AAC-LC 192 kbps) through standard Windows Media Foundation. Zero vendor SDK dependency.
use super::{
    cfg::VideoCodec,
    plan::{HZ, h264_level},
};
use std::{ffi::c_void, mem::size_of, path::Path, ptr::null_mut, sync::OnceLock};
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
        },
        Media::MediaFoundation::*,
        System::{Com::CoTaskMemFree, Variant::VARIANT},
    },
    core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, Result},
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};

pub(super) const AAC_BYTES_PER_SEC: u32 = 32_000;
pub(super) const AAC_FALLBACK_BYTES_PER_SEC: u32 = 24_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Qualcomm,
    Other,
}

pub(super) fn vendor_from_id(vendor_id: u32) -> GpuVendor {
    match vendor_id {
        0x10DE => GpuVendor::Nvidia,
        0x1002 | 0x1022 => GpuVendor::Amd,
        0x8086 => GpuVendor::Intel,
        0x5143 | 0x4D4F4351 => GpuVendor::Qualcomm,
        _ => GpuVendor::Other,
    }
}

unsafe fn detect_gpu_vendor(mgr: &IMFDXGIDeviceManager) -> GpuVendor {
    let Ok(handle) = mgr.OpenDeviceHandle() else { return GpuVendor::Other };
    let mut raw: *mut c_void = null_mut();
    let mut vendor = GpuVendor::Other;
    if mgr.LockDevice(handle, &ID3D11Device::IID, &mut raw, true).is_ok() && !raw.is_null() {
        let dev = ID3D11Device::from_raw(raw);
        if let Ok(dxgi) = dev.cast::<IDXGIDevice>()
            && let Ok(adapter) = dxgi.GetAdapter()
            && let Ok(desc) = adapter.GetDesc()
        {
            vendor = vendor_from_id(desc.VendorId);
        }
        drop(dev);
        let _ = mgr.UnlockDevice(handle, false);
    }
    let _ = mgr.CloseDeviceHandle(handle);
    vendor
}

#[repr(C)]
struct RawVar {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: u64,
    pad: u64,
}

fn var_bool(v: bool) -> VARIANT {
    assert_eq!(size_of::<RawVar>(), size_of::<VARIANT>());
    let raw = RawVar { vt: 11 /* VT_BOOL */, r1: 0, r2: 0, r3: 0, val: if v { 0xFFFF } else { 0 }, pad: 0 };
    unsafe { std::mem::transmute_copy(&raw) }
}

fn var_u32(v: u32) -> VARIANT {
    assert_eq!(size_of::<RawVar>(), size_of::<VARIANT>());
    let raw = RawVar { vt: 19 /* VT_UI4 */, r1: 0, r2: 0, r3: 0, val: v as u64, pad: 0 };
    unsafe { std::mem::transmute_copy(&raw) }
}

/// Safe wrapper for sending MTA-initialized COM handles (`ID3D11Texture2D`, `IMFDXGIDeviceManager`)
/// to the dedicated encoder thread (both threads use `COINIT_MULTITHREADED` + `ID3D11Multithread`).
pub(super) struct SendCom<T>(pub(super) T);
unsafe impl<T> Send for SendCom<T> {}

/// Tunes any hardware MFT video encoder (NVIDIA, AMD AMF, Intel QuickSync, Qualcomm) for smooth real-time
/// capture without multi-frame B-picture lookahead stalls, negotiating the best supported VBR mode per vendor.
unsafe fn tune_hardware_encoder(out: &IMFSinkWriter, stream: u32, bitrate_bps: u32, fps: u32, vendor: GpuVendor) {
    let mut api_raw = null_mut();
    if out.GetServiceForStream(stream, &GUID::zeroed(), &ICodecAPI::IID, &mut api_raw).is_err() || api_raw.is_null() {
        return;
    }
    let api = ICodecAPI::from_raw(api_raw);
    let set_if_ok = |key: &GUID, val: VARIANT| -> bool { api.SetValue(key, &val).is_ok() };
    // Zero B-frames eliminates reorder/lookahead texture holding across all vendors so RingPool never stalls.
    set_if_ok(&CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0));
    // Enable low-latency single-frame turnaround on AMD AMF, Intel QSV, Qualcomm, and fallback GPUs
    // while keeping NVIDIA NVENC's higher-quality non-low-latency rate control.
    set_if_ok(&CODECAPI_AVEncCommonLowLatency, var_bool(vendor != GpuVendor::Nvidia));
    // Balanced 50/100 real-time quality/speed trade-off supported across Intel QSV, AMD AMF, and NVIDIA MFTs.
    set_if_ok(&CODECAPI_AVEncCommonQualityVsSpeed, var_u32(50));
    set_if_ok(&CODECAPI_AVEncMPVGOPSize, var_u32(fps.max(30) * 2));
    // Vendor-agnostic rate-control negotiation:
    // 1) PeakConstrainedVBR (3) with 1.35x burst headroom
    // 2) UnconstrainedVBR (2) for Intel QSV / AMD AMF drivers that refuse PeakConstrainedVBR
    // 3) MeanBitRate CBR (0) fallback
    let peak = ((bitrate_bps as u64 * 135 / 100).min(150_000_000)) as u32;
    if set_if_ok(&CODECAPI_AVEncCommonRateControlMode, var_u32(3)) {
        set_if_ok(&CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate_bps));
        set_if_ok(&CODECAPI_AVEncCommonMaxBitRate, var_u32(peak));
    } else if set_if_ok(&CODECAPI_AVEncCommonRateControlMode, var_u32(2)) {
        set_if_ok(&CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate_bps));
    } else {
        set_if_ok(&CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate_bps));
    }
}

/// Builds the descending frame-rate negotiation ladder for arbitrary monitors (30..540+ Hz) and GPUs.
/// Ensures 4K high-refresh displays on integrated / older GPUs step cleanly down to 120 -> 60 -> 30 FPS
/// hardware encoding instead of failing outright, and caps CPU software fallback to `<= 60 FPS`.
pub(super) fn encoder_rate_ladder(requested_fps: u32, hardware: bool) -> Vec<u32> {
    let top = if hardware { requested_fps.clamp(1, 1000) } else { requested_fps.clamp(1, 60) };
    let mut rates = vec![top];
    let steps: &[u32] = if hardware { &[240, 180, 144, 120, 60, 30] } else { &[60, 30] };
    for &r in steps {
        if r < top && !rates.contains(&r) {
            rates.push(r);
        }
    }
    rates
}

/// Checks once whether this Windows PC has an HEVC video decoder MFT installed so `AutoHevc` never
/// produces an `.mp4` that the user's own PC (or Studio's library thumbnailer) cannot play back.
unsafe fn system_has_hevc_decoder(plat: *mut c_void) -> bool {
    static HAS_DEC: OnceLock<bool> = OnceLock::new();
    *HAS_DEC.get_or_init(|| {
        type MftEnumExFn = unsafe extern "system" fn(
            GUID,
            u32,
            *const MFT_REGISTER_TYPE_INFO,
            *const MFT_REGISTER_TYPE_INFO,
            *mut *mut *mut c_void,
            *mut u32,
        ) -> HRESULT;
        let Some(addr) = GetProcAddress(plat, c"MFTEnumEx".as_ptr().cast()) else { return false };
        let mft_enum_ex: MftEnumExFn = std::mem::transmute(addr);
        let in_type = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_HEVC };
        let flags = (MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_HARDWARE).0 as u32;
        let mut list: *mut *mut c_void = null_mut();
        let mut count = 0u32;
        let ok = mft_enum_ex(MFT_CATEGORY_VIDEO_DECODER, flags, &in_type, std::ptr::null(), &mut list, &mut count).is_ok() && count > 0;
        if !list.is_null() {
            for i in 0..count as usize {
                let raw = *list.add(i);
                if !raw.is_null() {
                    drop(IUnknown::from_raw(raw));
                }
            }
            CoTaskMemFree(Some(list.cast()));
        }
        ok
    })
}

type Create = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;

pub(super) struct Mf {
    plat: *mut c_void,
    media_type: Create,
    sample: Create,
    buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT,
    attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
    writer: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    manager: unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT,
    surface: unsafe extern "system" fn(*const GUID, *mut c_void, u32, i32, *mut *mut c_void) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
}

unsafe fn made<T: Interface>(f: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut p = null_mut();
    f(&mut p).ok()?;
    Ok(T::from_raw(p))
}

impl Mf {
    pub(super) unsafe fn load() -> Option<Mf> {
        let dll = |name: &str| LoadLibraryExW(crate::wide(name).as_ptr(), null_mut(), 0x800);
        let (plat, rw) = (dll("mfplat.dll"), dll("mfreadwrite.dll"));
        if plat.is_null() || rw.is_null() {
            return None;
        }
        let startup: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(GetProcAddress(plat, c"MFStartup".as_ptr().cast())?);
        let mf = Mf {
            plat,
            media_type: std::mem::transmute(GetProcAddress(plat, c"MFCreateMediaType".as_ptr().cast())?),
            sample: std::mem::transmute(GetProcAddress(plat, c"MFCreateSample".as_ptr().cast())?),
            buffer: std::mem::transmute(GetProcAddress(plat, c"MFCreateMemoryBuffer".as_ptr().cast())?),
            attributes: std::mem::transmute(GetProcAddress(plat, c"MFCreateAttributes".as_ptr().cast())?),
            writer: std::mem::transmute(GetProcAddress(rw, c"MFCreateSinkWriterFromURL".as_ptr().cast())?),
            manager: std::mem::transmute(GetProcAddress(plat, c"MFCreateDXGIDeviceManager".as_ptr().cast())?),
            surface: std::mem::transmute(GetProcAddress(plat, c"MFCreateDXGISurfaceBuffer".as_ptr().cast())?),
            shutdown: std::mem::transmute(GetProcAddress(plat, c"MFShutdown".as_ptr().cast())?),
        };
        if startup(MF_VERSION, MFSTARTUP_NOSOCKET).is_err() {
            std::mem::forget(mf);
            return None;
        }
        Some(mf)
    }

    pub(super) unsafe fn device_manager(&self, device: &ID3D11Device) -> Result<IMFDXGIDeviceManager> {
        let mut token = 0;
        let m: IMFDXGIDeviceManager = made(|p| (self.manager)(&mut token, p))?;
        m.ResetDevice(device, token)?;
        Ok(m)
    }

    unsafe fn kind(&self, major: &GUID, sub: &GUID) -> Result<IMFMediaType> {
        let t: IMFMediaType = made(|p| (self.media_type)(p))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        Ok(t)
    }

    unsafe fn picture(&self, sub: &GUID, w: i32, h: i32, fps: u32) -> Result<IMFMediaType> {
        let t = self.kind(&MFMediaType_Video, sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (fps.max(1) as u64) << 32 | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let area = MFVideoArea {
            OffsetX: MFOffset { fract: 0, value: 0 },
            OffsetY: MFOffset { fract: 0, value: 0 },
            Area: windows::Win32::Foundation::SIZE { cx: w, cy: h },
        };
        let bytes = std::slice::from_raw_parts((&area as *const MFVideoArea).cast::<u8>(), size_of::<MFVideoArea>());
        let _ = t.SetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes);
        let _ = t.SetBlob(&MF_MT_GEOMETRIC_APERTURE, bytes);
        Ok(t)
    }

    unsafe fn sound(&self, sub: &GUID) -> Result<IMFMediaType> {
        let t = self.kind(&MFMediaType_Audio, sub)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, HZ as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        Ok(t)
    }
}

impl Drop for Mf {
    fn drop(&mut self) {
        let _ = unsafe { (self.shutdown)() };
    }
}

pub(super) fn time_of(n: i64, fps: u32) -> i64 {
    n * 10_000_000 / fps.max(1) as i64
}

/// Exact contiguous `(sample_time_100ns, duration_100ns)` for `frames` stereo audio samples starting at `from`.
/// Eliminates 100 ns integer-truncation drift across `1024`-frame AAC blocks (`t0(k+1) == t0(k) + dur(k)` always).
pub(super) fn audio_sample_span(from: i64, frames: i64) -> (i64, i64) {
    let t0 = (from as i128 * 10_000_000 / HZ as i128) as i64;
    let t1 = ((from + frames.max(0)) as i128 * 10_000_000 / HZ as i128) as i64;
    (t0, (t1 - t0).max(1))
}

pub(super) struct Mp4<'a> {
    mf: &'a Mf,
    out: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
    pub(super) fps: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) used_hevc: bool,
}

impl<'a> Mp4<'a> {
    pub(super) unsafe fn create(
        mf: &'a Mf,
        path: &Path,
        w: i32,
        h: i32,
        fps: u32,
        bitrate_bps: u32,
        codec: VideoCodec,
        sound: bool,
        gpu: Option<&IMFDXGIDeviceManager>,
    ) -> Result<Mp4<'a>> {
        let mut last_err = None;
        if let Some(gpu_mgr) = gpu {
            let vendor = detect_gpu_vendor(gpu_mgr);
            let hw_rates = encoder_rate_ladder(fps, true);
            let try_hevc = codec == VideoCodec::AutoHevc && system_has_hevc_decoder(mf.plat);
            let codecs: &[bool] = if try_hevc { &[true, false] } else { &[false] };
            for &hevc in codecs {
                for &rate in &hw_rates {
                    let scaled_bps = if rate < fps.max(1) {
                        ((bitrate_bps as u64 * (rate.max(15) as u64) / (fps.max(15) as u64)).max(6_000_000)) as u32
                    } else {
                        bitrate_bps
                    };
                    let aac_rates: &[u32] = if sound { &[AAC_BYTES_PER_SEC, AAC_FALLBACK_BYTES_PER_SEC] } else { &[AAC_BYTES_PER_SEC] };
                    for &aac_bps in aac_rates {
                        match Self::create_with(mf, path, w, h, rate, scaled_bps, hevc, sound, aac_bps, Some(gpu_mgr), vendor) {
                            Ok(m) => return Ok(m),
                            Err(e) => {
                                let _ = std::fs::remove_file(path);
                                last_err = Some(e);
                            }
                        }
                    }
                }
            }
        }
        // Universal CPU software H.264 MFT fallback: guarantees recording works even on PCs/VMs/drivers
        // with no hardware video encoder MFT while keeping D3D11/WGC frame capture intact.
        for &rate in &encoder_rate_ladder(fps, false) {
            let sw_bps = bitrate_bps.min(28_000_000);
            let aac_rates: &[u32] = if sound { &[AAC_BYTES_PER_SEC, AAC_FALLBACK_BYTES_PER_SEC] } else { &[AAC_BYTES_PER_SEC] };
            for &aac_bps in aac_rates {
                match Self::create_with(mf, path, w, h, rate, sw_bps, false, sound, aac_bps, None, GpuVendor::Other) {
                    Ok(m) => return Ok(m),
                    Err(e) => {
                        let _ = std::fs::remove_file(path);
                        last_err = Some(e);
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(windows::core::Error::empty))
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn create_with(
        mf: &'a Mf,
        path: &Path,
        w: i32,
        h: i32,
        fps: u32,
        bitrate_bps: u32,
        hevc: bool,
        sound: bool,
        aac_bps: u32,
        gpu: Option<&IMFDXGIDeviceManager>,
        vendor: GpuVendor,
    ) -> Result<Mp4<'a>> {
        let a: IMFAttributes = made(|p| (mf.attributes)(p, 3))?;
        let _ = a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
        if let Some(gpu) = gpu {
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, gpu)?;
        }
        let url = crate::wide(&path.to_string_lossy());
        let out: IMFSinkWriter = made(|p| (mf.writer)(PCWSTR(url.as_ptr()), null_mut(), a.as_raw(), p))?;

        let subtype = if hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 };
        let coded = mf.picture(subtype, w, h, fps)?;
        coded.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
        if hevc {
            let _ = coded.SetUINT32(&MF_MT_MPEG2_PROFILE, 1); // HEVC Main
        } else {
            coded.SetUINT32(&MF_MT_MPEG2_PROFILE, 100)?; // H.264 High
            coded.SetUINT32(&MF_MT_MPEG2_LEVEL, h264_level(w, h, fps))?; // 5.2 for >60fps or >1080p
        }
        let video = out.AddStream(&coded)?;
        let raw = mf.picture(&MFVideoFormat_RGB32, w, h, fps)?;
        raw.SetUINT32(&MF_MT_DEFAULT_STRIDE, w as u32 * 4)?;
        out.SetInputMediaType(video, &raw, None)?;
        if gpu.is_some() {
            tune_hardware_encoder(&out, video, bitrate_bps, fps, vendor);
        }

        let mut audio = None;
        if sound {
            let coded_a = mf.sound(&MFAudioFormat_AAC)?;
            coded_a.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, aac_bps)?;
            let i = out.AddStream(&coded_a)?;
            let raw_a = mf.sound(&MFAudioFormat_PCM)?;
            raw_a.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            raw_a.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, HZ as u32 * 4)?;
            out.SetInputMediaType(i, &raw_a, None)?;
            audio = Some(i);
        }
        out.BeginWriting()?;
        Ok(Mp4 { mf, out, video, audio, fps: fps.max(1), used_hevc: hevc })
    }

    unsafe fn write(&self, stream: u32, data: &[u8], at: i64, len: i64) -> Result<()> {
        let b: IMFMediaBuffer = made(|p| (self.mf.buffer)(data.len() as u32, p))?;
        let mut to = null_mut();
        b.Lock(&mut to, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
        b.Unlock()?;
        b.SetCurrentLength(data.len() as u32)?;
        self.send(stream, &b, at, len)
    }

    unsafe fn send(&self, stream: u32, b: &IMFMediaBuffer, at: i64, len: i64) -> Result<()> {
        let s: IMFSample = made(|p| (self.mf.sample)(p))?;
        s.AddBuffer(b)?;
        s.SetSampleTime(at)?;
        s.SetSampleDuration(len)?;
        self.out.WriteSample(stream, &s)
    }

    pub(super) unsafe fn frame(&self, px: &[u8], n: i64) -> Result<()> {
        let t0 = time_of(n, self.fps);
        let t1 = time_of(n + 1, self.fps);
        self.write(self.video, px, t0, (t1 - t0).max(1))
    }

    pub(super) unsafe fn frame_on_gpu(&self, t: &ID3D11Texture2D, n: i64) -> Result<()> {
        let b: IMFMediaBuffer = made(|p| (self.mf.surface)(&ID3D11Texture2D::IID, t.as_raw(), 0, 0, p))?;
        b.SetCurrentLength(b.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
        let t0 = time_of(n, self.fps);
        let t1 = time_of(n + 1, self.fps);
        self.send(self.video, &b, t0, (t1 - t0).max(1))
    }

    pub(super) unsafe fn sound(&self, pcm: &[u8], from: i64) -> Result<()> {
        let Some(i) = self.audio else { return Ok(()) };
        let frames = pcm.len() as i64 / 4;
        if frames <= 0 {
            return Ok(());
        }
        let (t0, dur) = audio_sample_span(from, frames);
        self.write(i, pcm, t0, dur)
    }

    pub(super) unsafe fn finish(self) -> Result<()> {
        self.out.Finalize()
    }
}

#[cfg(test)]
pub(super) struct Played {
    pub(super) size: (usize, usize),
    pub(super) px: Vec<u8>,
    pub(super) pcm: Vec<i16>,
    pub(super) end: i64,
    pub(super) frames: usize,
    pub(super) sound: usize,
}

#[cfg(test)]
pub(super) unsafe fn play(mf: &Mf, path: &Path, at: i64) -> Result<Played> {
    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let rw = LoadLibraryExW(crate::wide("mfreadwrite.dll").as_ptr(), null_mut(), 0x800);
    let open: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT = std::mem::transmute(GetProcAddress(rw, c"MFCreateSourceReaderFromURL".as_ptr().cast()).unwrap());
    let a: IMFAttributes = made(|p| (mf.attributes)(p, 1))?;
    a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
    let url = crate::wide(&path.to_string_lossy());
    let r: IMFSourceReader = made(|p| open(PCWSTR(url.as_ptr()), a.as_raw(), p))?;
    r.SetCurrentMediaType(VIDEO, None, &mf.kind(&MFMediaType_Video, &MFVideoFormat_RGB32)?)?;
    let t = r.GetCurrentMediaType(VIDEO)?;
    let wh = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
    let mut out = Played { size: ((wh >> 32) as usize, wh as u32 as usize), px: Vec::new(), pcm: Vec::new(), end: 0, frames: 0, sound: 0 };
    let next = |stream: u32| -> Result<Option<(i64, Vec<u8>)>> {
        loop {
            let (mut flags, mut time, mut s) = (0u32, 0i64, None);
            r.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut s))?;
            if let Some(s) = s {
                let b = s.ConvertToContiguousBuffer()?;
                let (mut p, mut n) = (null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n))?;
                let v = std::slice::from_raw_parts(p, n as usize).to_vec();
                b.Unlock()?;
                return Ok(Some((time, v)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
        }
    };
    while let Some((time, px)) = next(VIDEO)? {
        if time <= at {
            out.px = px;
        }
        out.end = time;
        out.frames += 1;
    }
    let ((w, h), up) = (out.size, |v: usize| v.next_multiple_of(16));
    if out.px.len() == up(w) * up(h) * 4 {
        out.px = out.px.chunks(up(w) * 4).take(h).flat_map(|row| &row[..w * 4]).copied().collect();
    }
    assert!(out.px.is_empty() || out.px.len() == w * h * 4, "{} bytes for {w}x{h}", out.px.len());
    if r.SetCurrentMediaType(AUDIO, None, &mf.kind(&MFMediaType_Audio, &MFAudioFormat_PCM)?).is_ok() {
        while let Some((_, pcm)) = next(AUDIO)? {
            out.sound += pcm.len() / 4;
            for ch in pcm.chunks_exact(2) {
                out.pcm.push(i16::from_le_bytes([ch[0], ch[1]]));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aac_timestamps_have_zero_cumulative_rounding_gaps() {
        let mut from = 0i64;
        let mut expected_t0 = 0i64;
        for _ in 0..5_000 {
            let (t0, dur) = audio_sample_span(from, 1024);
            assert_eq!(t0, expected_t0, "timestamp gap/overlap at sample {from}");
            assert!(dur == 213_333 || dur == 213_334, "unexpected 1024-frame duration {dur}");
            expected_t0 = t0 + dur;
            from += 1024;
        }
        // 3072 frames @ 48 kHz == exact 64.0000 ms (640_000 * 100ns)
        let (t_3072, _) = audio_sample_span(3072, 1024);
        assert_eq!(t_3072, 640_000);
    }

    #[test]
    fn encoder_rate_ladder_covers_high_hz_4k_downstep_and_cpu_cap() {
        assert_eq!(encoder_rate_ladder(360, true), vec![360, 240, 180, 144, 120, 60, 30]);
        assert_eq!(encoder_rate_ladder(180, true), vec![180, 144, 120, 60, 30]);
        assert_eq!(encoder_rate_ladder(144, true), vec![144, 120, 60, 30]);
        assert_eq!(encoder_rate_ladder(60, true), vec![60, 30]);
        assert_eq!(encoder_rate_ladder(30, true), vec![30]);
        // Software CPU fallback caps cleanly at 60 -> 30 FPS on any monitor.
        assert_eq!(encoder_rate_ladder(240, false), vec![60, 30]);
        assert_eq!(encoder_rate_ladder(30, false), vec![30]);
    }

    #[test]
    fn vendor_from_id_classifies_all_vendors() {
        assert_eq!(vendor_from_id(0x10DE), GpuVendor::Nvidia);
        assert_eq!(vendor_from_id(0x1002), GpuVendor::Amd);
        assert_eq!(vendor_from_id(0x1022), GpuVendor::Amd);
        assert_eq!(vendor_from_id(0x8086), GpuVendor::Intel);
        assert_eq!(vendor_from_id(0x5143), GpuVendor::Qualcomm);
        assert_eq!(vendor_from_id(0x4D4F4351), GpuVendor::Qualcomm);
        assert_eq!(vendor_from_id(0x1234), GpuVendor::Other);
    }
}
