//! Screen recording: MP4 writer (Hardware HEVC Main / H.264 High Level 5.2 + PeakConstrainedVBR via ICodecAPI
//! + BT.709 + AAC 192 kbps) through standard Windows Media Foundation. Zero NVIDIA / NVENC DLL dependency.
use super::{
    cfg::VideoCodec,
    plan::{HZ, h264_level},
};
use std::{ffi::c_void, mem::size_of, path::Path, ptr::null_mut};
use windows::{
    Win32::{
        Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D},
        Media::MediaFoundation::*,
        System::Variant::VARIANT,
    },
    core::{GUID, HRESULT, Interface, PCWSTR, Result},
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};

pub(super) const AAC_BYTES_PER_SEC: u32 = 24_000;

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

/// Tunes the hardware MFT encoder for smooth real-time gaming capture without NVENC silicon saturation
/// or multi-frame B-picture lookahead GPU stalls.
unsafe fn tune_hardware_encoder(out: &IMFSinkWriter, stream: u32, bitrate_bps: u32, fps: u32) {
    let mut api_raw = null_mut();
    if out.GetServiceForStream(stream, &GUID::zeroed(), &ICodecAPI::IID, &mut api_raw).is_err() || api_raw.is_null() {
        return;
    }
    let api = ICodecAPI::from_raw(api_raw);
    let set_if_ok = |key: &GUID, val: VARIANT| -> bool {
        let modifiable = api.IsModifiable(key).is_ok();
        if modifiable {
            api.SetValue(key, &val).is_ok()
        } else {
            api.SetValue(key, &val).is_ok()
        }
    };
    // Zero B-frames eliminates reorder/lookahead texture holding so GPU RingPool never stalls NVENC.
    set_if_ok(&CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0));
    // Keep WebRTC CBR low-latency spikes off while letting P4 balanced preset encode at <2 ms/frame.
    set_if_ok(&CODECAPI_AVEncCommonLowLatency, var_bool(false));
    set_if_ok(&CODECAPI_AVEncCommonQualityVsSpeed, var_u32(50));
    // 2-second keyframe interval keeps scrubbing instant and detail crisp.
    set_if_ok(&CODECAPI_AVEncMPVGOPSize, var_u32(fps.max(30) * 2));
    // PeakConstrainedVBR (3) with 1.35x burst headroom capped at 150 Mbps for smooth NVMe writes & playback.
    let peak = ((bitrate_bps as u64 * 135 / 100).min(150_000_000)) as u32;
    if set_if_ok(&CODECAPI_AVEncCommonRateControlMode, var_u32(3)) {
        set_if_ok(&CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate_bps));
        set_if_ok(&CODECAPI_AVEncCommonMaxBitRate, var_u32(peak));
    } else {
        set_if_ok(&CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate_bps));
    }
}

type Create = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;

pub(super) struct Mf {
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
        let mut rates = vec![fps.max(1)];
        if fps > 120 {
            for r in [240u32, 120u32] {
                if (r <= fps || r == 120) && !rates.contains(&r) {
                    rates.push(r);
                }
            }
        }
        let codecs: &[bool] = if codec == VideoCodec::AutoHevc && gpu.is_some() { &[true, false] } else { &[false] };
        let mut last_err = None;
        for &hevc in codecs {
            for &rate in &rates {
                match Self::create_with(mf, path, w, h, rate, bitrate_bps, hevc, sound, gpu) {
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

    unsafe fn create_with(
        mf: &'a Mf,
        path: &Path,
        w: i32,
        h: i32,
        fps: u32,
        bitrate_bps: u32,
        hevc: bool,
        sound: bool,
        gpu: Option<&IMFDXGIDeviceManager>,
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
            tune_hardware_encoder(&out, video, bitrate_bps, fps);
        }

        let mut audio = None;
        if sound {
            let coded_a = mf.sound(&MFAudioFormat_AAC)?;
            coded_a.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AAC_BYTES_PER_SEC)?;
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
}
