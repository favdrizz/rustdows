//! Screen recording: D3D11 zero-copy capture (Desktop Duplication + 16-surface ring pool + BT.709 VideoProcessor).
use super::{mp4::Mf, plan::Rt};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0,
                D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
            },
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::IMFDXGIDeviceManager,
        UI::WindowsAndMessaging::HCURSOR,
    },
    core::{Interface, Result},
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};

const PATCH: i32 = 256;
const RING_LEN: usize = 24;

pub(super) struct RingPool {
    textures: Vec<ID3D11Texture2D>,
    next: usize,
}

impl RingPool {
    pub(super) unsafe fn new(device: &ID3D11Device, size: (i32, i32)) -> Result<Self> {
        let mut textures = Vec::with_capacity(RING_LEN);
        for _ in 0..RING_LEN {
            textures.push(texture(device, size, 0)?);
        }
        Ok(Self { textures, next: 0 })
    }

    pub(super) fn take(&mut self) -> ID3D11Texture2D {
        let t = self.textures[self.next].clone();
        self.next = (self.next + 1) % self.textures.len();
        t
    }
}

/// Hardware D3D11 VideoProcessor scaler with BT.709 color accuracy for arbitrary window/monitor resizes.
pub(super) struct VideoBlitter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    in_size: (u32, u32),
    out_size: (u32, u32),
}

impl VideoBlitter {
    pub(super) unsafe fn new(device: &ID3D11Device, ctx: &ID3D11DeviceContext, in_size: (u32, u32), out_size: (u32, u32)) -> Result<Self> {
        let vdev: ID3D11VideoDevice = device.cast()?;
        let vctx: ID3D11VideoContext = ctx.cast()?;
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            InputWidth: in_size.0.max(2),
            InputHeight: in_size.1.max(2),
            OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            OutputWidth: out_size.0.max(2),
            OutputHeight: out_size.1.max(2),
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = vdev.CreateVideoProcessorEnumerator(&desc)?;
        let vp = vdev.CreateVideoProcessor(&enumerator, 0)?;
        let cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
        vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &cs);
        vctx.VideoProcessorSetOutputColorSpace(&vp, &cs);
        Ok(Self { vdev, vctx, enumerator, vp, in_size, out_size })
    }

    pub(super) unsafe fn blit(&mut self, device: &ID3D11Device, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D, dst: &ID3D11Texture2D) -> Result<()> {
        let mut sdesc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut sdesc);
        let sw = sdesc.Width.max(2);
        let sh = sdesc.Height.max(2);
        if (sw, sh) != self.in_size {
            *self = Self::new(device, ctx, (sw, sh), self.out_size)?;
        }
        let (ow, oh) = (self.out_size.0 as f64, self.out_size.1 as f64);
        let scale = (ow / sw as f64).min(oh / sh as f64);
        let dw = ((sw as f64 * scale).round() as i32).clamp(2, self.out_size.0 as i32);
        let dh = ((sh as f64 * scale).round() as i32).clamp(2, self.out_size.1 as i32);
        let dx = (self.out_size.0 as i32 - dw) / 2;
        let dy = (self.out_size.1 as i32 - dh) / 2;

        let src_rect = RECT { left: 0, top: 0, right: sw as i32, bottom: sh as i32 };
        let dst_rect = RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh };
        let bg = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
        self.vctx.VideoProcessorSetOutputBackgroundColor(&self.vp, false, &bg);
        self.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&src_rect));
        self.vctx.VideoProcessorSetStreamDestRect(&self.vp, 0, true, Some(&dst_rect));
        self.vctx.VideoProcessorSetOutputTargetRect(&self.vp, true, Some(&RECT { left: 0, top: 0, right: self.out_size.0 as i32, bottom: self.out_size.1 as i32 }));

        let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut iv = None;
        let mut ov = None;
        self.vdev.CreateVideoProcessorInputView(src, &self.enumerator, &ivd, Some(&mut iv))?;
        self.vdev.CreateVideoProcessorOutputView(dst, &self.enumerator, &ovd, Some(&mut ov))?;
        let iv = iv.ok_or_else(windows::core::Error::empty)?;
        let ov = ov.ok_or_else(windows::core::Error::empty)?;
        let stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(Some(iv.clone())), ..Default::default() };
        let res = self.vctx.VideoProcessorBlt(&self.vp, &ov, 0, &[stream]);
        drop(iv);
        res
    }
}

pub(super) struct Gpu {
    pub(super) device: ID3D11Device,
    pub(super) ctx: ID3D11DeviceContext,
    output: IDXGIOutput1,
    frames: Option<IDXGIOutputDuplication>,
    tried: Instant,
    last_ok: Instant,
    from: (i32, i32),
    monitor: (u32, u32),
    size: (i32, i32),
    last: ID3D11Texture2D,
    ring: RingPool,
    blitter: Option<VideoBlitter>,
    patch: ID3D11Texture2D,
    pub(super) manager: IMFDXGIDeviceManager,
}

/// Lightweight DXGI Desktop Duplication monitor capture bound to an existing `ID3D11Device`
/// (used by `Wgc` as a zero-interruption fallback when an Exclusive Fullscreen / Direct-Flip game stalls WGC window capture).
pub(super) struct DxgiMonitorDup {
    output: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    tried: Instant,
}

impl DxgiMonitorDup {
    pub(super) unsafe fn new(device: &ID3D11Device, mon_rect: Rt) -> Option<Self> {
        let dxgi: IDXGIDevice = device.cast().ok()?;
        let adapter = dxgi.GetAdapter().ok()?;
        let cx = (mon_rect.0 + mon_rect.2) / 2;
        let cy = (mon_rect.1 + mon_rect.3) / 2;
        let mut fallback_out = None;
        for o in 0.. {
            let Ok(output) = adapter.EnumOutputs(o) else { break };
            let Ok(d) = output.GetDesc() else { continue };
            let m = d.DesktopCoordinates;
            if let Ok(out1) = output.cast::<IDXGIOutput1>() {
                if fallback_out.is_none() {
                    fallback_out = Some(out1.clone());
                }
                if cx >= m.left && cx < m.right && cy >= m.top && cy < m.bottom {
                    return Some(Self { output: out1, dupl: None, tried: Instant::now() - Duration::from_secs(1) });
                }
            }
        }
        fallback_out.map(|output| Self { output, dupl: None, tried: Instant::now() - Duration::from_secs(1) })
    }

    pub(super) unsafe fn copy_latest(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        last: &ID3D11Texture2D,
        size: (i32, i32),
        blitter: &mut Option<VideoBlitter>,
    ) -> bool {
        let Some(dupl) = self.dupl.clone() else {
            if self.tried.elapsed() > Duration::from_millis(60) {
                self.tried = Instant::now();
                self.dupl = self.output.DuplicateOutput(device).ok();
            }
            return false;
        };
        let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        if let Err(e) = dupl.AcquireNextFrame(0, &mut info, &mut res) {
            if e.code() != DXGI_ERROR_WAIT_TIMEOUT {
                self.dupl = None;
            }
            return false;
        }
        let mut fresh = false;
        if info.LastPresentTime != 0 {
            if let Some(src) = res.and_then(|r: IDXGIResource| r.cast::<ID3D11Texture2D>().ok()) {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                src.GetDesc(&mut desc);
                if desc.Width as i32 == size.0 && desc.Height as i32 == size.1 {
                    ctx.CopyResource(last, &src);
                    fresh = true;
                } else {
                    if blitter.is_none() {
                        *blitter = VideoBlitter::new(device, ctx, (desc.Width, desc.Height), (size.0 as u32, size.1 as u32)).ok();
                    }
                    if let Some(b) = blitter.as_mut() {
                        if b.blit(device, ctx, &src, last).is_ok() {
                            fresh = true;
                        }
                    }
                }
            }
        }
        if dupl.ReleaseFrame().is_err() {
            self.dupl = None;
        }
        fresh
    }
}

/// Finds the DXGI adapter and output that drive the monitor containing `r`'s center point.
/// Works across multi-GPU desktops and hybrid Intel/AMD + NVIDIA Optimus gaming laptops.
pub(super) unsafe fn adapter_for_rect(r: Rt) -> Option<IDXGIAdapter1> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
    let cx = (r.0 + r.2) / 2;
    let cy = (r.1 + r.3) / 2;
    for a in 0.. {
        let Ok(adapter) = factory.EnumAdapters1(a) else { break };
        for o in 0.. {
            let Ok(output) = adapter.EnumOutputs(o) else { break };
            let Ok(d) = output.GetDesc() else { continue };
            let m = d.DesktopCoordinates;
            if cx >= m.left && cx < m.right && cy >= m.top && cy < m.bottom {
                return Some(adapter);
            }
        }
    }
    None
}

unsafe fn output_of(r: Rt) -> Option<(IDXGIAdapter1, IDXGIOutput1, RECT)> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
    let cx = (r.0 + r.2) / 2;
    let cy = (r.1 + r.3) / 2;
    let mut center_match = None;
    for a in 0.. {
        let Ok(adapter) = factory.EnumAdapters1(a) else { break };
        for o in 0.. {
            let Ok(output) = adapter.EnumOutputs(o) else { break };
            let Ok(d) = output.GetDesc() else { continue };
            let m = d.DesktopCoordinates;
            let upright = d.Rotation == DXGI_MODE_ROTATION_IDENTITY || d.Rotation == DXGI_MODE_ROTATION_UNSPECIFIED;
            if !upright {
                continue;
            }
            if r.0 >= m.left && r.1 >= m.top && r.2 <= m.right && r.3 <= m.bottom {
                return Some((adapter, output.cast().ok()?, m));
            }
            if center_match.is_none() && cx >= m.left && cx < m.right && cy >= m.top && cy < m.bottom
                && let Ok(out1) = output.cast::<IDXGIOutput1>()
            {
                center_match = Some((adapter.clone(), out1, m));
            }
        }
    }
    center_match
}

pub(super) unsafe fn create_device(adapter: Option<&IDXGIAdapter1>) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    let dll = LoadLibraryExW(crate::wide("d3d11.dll").as_ptr(), std::ptr::null_mut(), 0x800);
    if dll.is_null() {
        return None;
    }
    type Create = unsafe extern "system" fn(
        *mut std::ffi::c_void,
        i32,
        isize,
        u32,
        *const i32,
        u32,
        u32,
        *mut Option<ID3D11Device>,
        *mut i32,
        *mut Option<ID3D11DeviceContext>,
    ) -> windows::core::HRESULT;
    let create: Create = std::mem::transmute(GetProcAddress(dll, c"D3D11CreateDevice".as_ptr().cast())?);
    let levels = [
        D3D_FEATURE_LEVEL_11_1.0,
        D3D_FEATURE_LEVEL_11_0.0,
        D3D_FEATURE_LEVEL_10_1.0,
        D3D_FEATURE_LEVEL_10_0.0,
    ];
    let (raw_adapter, drv) = match adapter {
        Some(a) => (a.as_raw(), D3D_DRIVER_TYPE_UNKNOWN.0),
        None => (std::ptr::null_mut(), D3D_DRIVER_TYPE_HARDWARE.0),
    };
    // Try with VIDEO_SUPPORT first (hardware VideoProcessor scaler), falling back to plain BGRA_SUPPORT
    // for older integrated GPUs / WDDM drivers that refuse D3D11_CREATE_DEVICE_VIDEO_SUPPORT.
    for flags in [
        (D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).0,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
    ] {
        let (mut device, mut ctx) = (None, None);
        if create(raw_adapter, drv, 0, flags, levels.as_ptr(), levels.len() as u32, D3D11_SDK_VERSION, &mut device, std::ptr::null_mut(), &mut ctx).is_ok()
            && let (Some(device), Some(ctx)) = (device, ctx)
        {
            if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            return Some((device, ctx));
        }
    }
    None
}

fn area(x: i32, y: i32, w: i32, h: i32) -> D3D11_BOX {
    D3D11_BOX { left: x as u32, top: y as u32, front: 0, right: (x + w) as u32, bottom: (y + h) as u32, back: 1 }
}

impl Gpu {
    pub(super) unsafe fn open(mf: &Mf, r: Rt, size: (i32, i32)) -> Option<Gpu> {
        let mut g = Gpu::prepare(mf, r, size)?;
        g.frames = Some(g.output.DuplicateOutput(&g.device).ok()?);
        g.last_ok = Instant::now();
        (0..5).any(|_| g.update(200)).then_some(g)
    }

    pub(super) fn stalled_ms(&self) -> u64 {
        if self.frames.is_none() {
            self.last_ok.elapsed().as_millis() as u64
        } else {
            0
        }
    }

    pub(super) unsafe fn poll_recover(&mut self) {
        if self.frames.is_none() {
            let _ = self.update(0);
        }
    }

    pub(super) unsafe fn prepare(mf: &Mf, r: Rt, size: (i32, i32)) -> Option<Gpu> {
        if size != ((r.2 - r.0) & !1, (r.3 - r.1) & !1) {
            return None;
        }
        let (adapter, output, m) = output_of(r)?;
        let (device, ctx) = create_device(Some(&adapter))?;
        let manager = mf.device_manager(&device).ok()?;
        let last = texture(&device, size, 0).ok()?;
        let ring = RingPool::new(&device, size).ok()?;
        let patch = texture(&device, (PATCH, PATCH), D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32).ok()?;
        let monitor = ((m.right - m.left) as u32, (m.bottom - m.top) as u32);
        let blitter = VideoBlitter::new(&device, &ctx, monitor, (size.0 as u32, size.1 as u32)).ok();
        let now = Instant::now();
        Some(Gpu { device, ctx, output, frames: None, tried: now, last_ok: now, from: (r.0 - m.left, r.1 - m.top), monitor, size, last, ring, blitter, patch, manager })
    }

    unsafe fn update(&mut self, wait_ms: u32) -> bool {
        let Some(frames) = self.frames.clone() else {
            if self.tried.elapsed() > Duration::from_millis(60) {
                self.tried = Instant::now();
                // Accept any display resolution (including stretched 4:3/5:4 games) and scale smoothly via VideoBlitter.
                self.frames = self.output.DuplicateOutput(&self.device).ok();
                if self.frames.is_some() {
                    self.last_ok = Instant::now();
                }
            }
            return false;
        };
        let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        if let Err(e) = frames.AcquireNextFrame(wait_ms, &mut info, &mut res) {
            if e.code() != DXGI_ERROR_WAIT_TIMEOUT {
                self.frames = None;
            } else {
                self.last_ok = Instant::now();
            }
            return false;
        }
        self.last_ok = Instant::now();
        let mut new = false;
        if info.LastPresentTime != 0 {
            if let Some(t) = res.and_then(|r: IDXGIResource| r.cast::<ID3D11Texture2D>().ok()) {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                t.GetDesc(&mut desc);
                if self.from == (0, 0) && desc.Width as i32 == self.size.0 && desc.Height as i32 == self.size.1 {
                    self.ctx.CopyResource(&self.last, &t);
                    new = true;
                } else if (desc.Width, desc.Height) == self.monitor
                    && self.from.0 >= 0
                    && self.from.1 >= 0
                    && self.from.0 + self.size.0 <= desc.Width as i32
                    && self.from.1 + self.size.1 <= desc.Height as i32
                {
                    self.ctx.CopySubresourceRegion(&self.last, 0, 0, 0, 0, &t, 0, Some(&area(self.from.0, self.from.1, self.size.0, self.size.1)));
                    new = true;
                } else {
                    if self.blitter.is_none() {
                        self.blitter = VideoBlitter::new(&self.device, &self.ctx, (desc.Width, desc.Height), (self.size.0 as u32, self.size.1 as u32)).ok();
                    }
                    if let Some(b) = self.blitter.as_mut() {
                        if b.blit(&self.device, &self.ctx, &t, &self.last).is_ok() {
                            new = true;
                        }
                    }
                }
            }
        }
        if frames.ReleaseFrame().is_err() {
            self.frames = None;
        }
        new
    }

    pub(super) unsafe fn grab(&mut self, pointer: Option<(HCURSOR, i32, i32)>) -> Result<ID3D11Texture2D> {
        self.update(0);
        let t = self.ring.take();
        self.ctx.CopyResource(&t, &self.last);
        if let Some((cursor, x, y)) = pointer {
            draw_pointer(&self.ctx, &self.patch, &t, self.size, cursor, x, y)?;
        }
        Ok(t)
    }

    #[cfg(test)]
    pub(super) unsafe fn upload(&self, px: &[u8]) -> Result<ID3D11Texture2D> {
        let t = texture(&self.device, self.size, 0)?;
        self.ctx.UpdateSubresource(&t, 0, None, px.as_ptr().cast(), self.size.0 as u32 * 4, 0);
        Ok(t)
    }
}

pub(super) unsafe fn draw_pointer(ctx: &ID3D11DeviceContext, patch: &ID3D11Texture2D, t: &ID3D11Texture2D, size: (i32, i32), cursor: HCURSOR, x: i32, y: i32) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx};
    let (l, u) = (x.max(0), y.max(0));
    let (w, h) = ((x + PATCH).min(size.0) - l, (y + PATCH).min(size.1) - u);
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    ctx.CopySubresourceRegion(patch, 0, 0, 0, 0, t, 0, Some(&area(l, u, w, h)));
    let s: IDXGISurface1 = patch.cast()?;
    let dc = s.GetDC(false)?;
    let _ = DrawIconEx(dc, x - l, y - u, cursor.into(), 0, 0, 0, None, DI_NORMAL);
    s.ReleaseDC(None)?;
    ctx.CopySubresourceRegion(t, 0, l as u32, u as u32, 0, patch, 0, Some(&area(0, 0, w, h)));
    Ok(())
}

pub(super) unsafe fn texture(device: &ID3D11Device, size: (i32, i32), misc: u32) -> Result<ID3D11Texture2D> {
    let d = D3D11_TEXTURE2D_DESC {
        Width: size.0.max(2) as u32,
        Height: size.1.max(2) as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc,
    };
    let mut t = None;
    device.CreateTexture2D(&d, None, Some(&mut t))?;
    t.ok_or_else(windows::core::Error::empty)
}
