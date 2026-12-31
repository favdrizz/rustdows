//! Screen recording via Windows.Graphics.Capture (`CreateForWindow` / `CreateForMonitor`).
//! - 4-slot frame pool with strict `Direct3D11CaptureFrame` lifetime & explicit `.Close()` (zero pool starvation)
//! - Alt+Tab safe: minimized/iconic games lock the encoder canvas to native monitor size and hold the last crisp frame
//! - Automatic Exclusive Fullscreen / Direct-Flip stall recovery: if a foreground non-iconic game stops feeding
//!   `WgcTarget::Window` for >= 1.2 s, seamlessly switches to DXGI monitor scanout on the exact same `ID3D11Device`!

use super::{
    gpu::{DxgiMonitorDup, RingPool, VideoBlitter, adapter_for_rect, create_device, texture},
    mp4::Mf,
    plan::{self, Rt},
};
use std::time::{Duration, Instant};
use windows::{
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        Media::MediaFoundation::IMFDXGIDeviceManager,
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Interface, Result, factory},
};

const WGC_POOL_BUFFERS: i32 = 4;

pub(super) enum WgcTarget {
    Window(isize),
    Monitor(isize),
}

pub(super) struct Wgc {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    _d3d_rt: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    window_hwnd: Option<isize>,
    monitor_rect: Rt,
    pub(super) manager: IMFDXGIDeviceManager,
    pub(super) size: (i32, i32),
    last: ID3D11Texture2D,
    ring: RingPool,
    blitter: Option<VideoBlitter>,
    content_size: (u32, u32),
    has_frame: bool,
    last_fresh: Instant,
    dxgi_fallback: Option<DxgiMonitorDup>,
}

impl Wgc {
    pub(super) fn supported() -> bool {
        GraphicsCaptureSession::IsSupported().unwrap_or(false)
    }

    pub(super) unsafe fn open(
        mf: &Mf,
        target: WgcTarget,
        monitor_rect: Rt,
        show_cursor: bool,
        hide_yellow_border: bool,
    ) -> Result<Self> {
        // Bind to the specific DXGI adapter driving `monitor_rect` first so hybrid Optimus / dual-GPU laptops
        // share the same GPU between WGC and `DxgiMonitorDup` scanout fallback.
        let mon_adapter = adapter_for_rect(monitor_rect);
        let (device, ctx) = create_device(mon_adapter.as_ref())
            .or_else(|| create_device(None))
            .ok_or_else(windows::core::Error::empty)?;
        let manager = mf.device_manager(&device)?;
        Self::open_on_existing_device(device, ctx, manager, target, monitor_rect, show_cursor, hide_yellow_border)
    }

    pub(super) unsafe fn open_on_existing_device(
        device: ID3D11Device,
        ctx: ID3D11DeviceContext,
        manager: IMFDXGIDeviceManager,
        target: WgcTarget,
        monitor_rect: Rt,
        show_cursor: bool,
        hide_yellow_border: bool,
    ) -> Result<Self> {
        let monitor_size = ((monitor_rect.2 - monitor_rect.0).max(640), (monitor_rect.3 - monitor_rect.1).max(360));
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let (item, window_hwnd): (GraphicsCaptureItem, Option<isize>) = match target {
            WgcTarget::Window(hw) => (interop.CreateForWindow(HWND(hw as *mut _))?, Some(hw)),
            WgcTarget::Monitor(hm) => (interop.CreateForMonitor(HMONITOR(hm as *mut _))?, None),
        };
        let sz = item.Size().unwrap_or(SizeInt32 { Width: 0, Height: 0 });
        let is_iconic = window_hwnd.is_some_and(|hw| windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hw as _) != 0);
        let is_zoomed = window_hwnd.is_some_and(|hw| windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed(hw as _) != 0);
        let (enc_w, enc_h) = match target {
            WgcTarget::Window(_) => plan::resolve_window_canvas((sz.Width, sz.Height), monitor_size, is_iconic, is_zoomed),
            WgcTarget::Monitor(_) => plan::video_size(sz.Width.max(monitor_size.0).max(640), sz.Height.max(monitor_size.1).max(360)),
        };

        let dxgi: IDXGIDevice = device.cast()?;
        let rt_insp = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
        let d3d_rt: IDirect3DDevice = rt_insp.cast()?;
        let init_sz = if is_iconic || sz.Width < 320 || sz.Height < 200 {
            SizeInt32 { Width: enc_w, Height: enc_h }
        } else {
            SizeInt32 { Width: sz.Width.max(2), Height: sz.Height.max(2) }
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d_rt, DirectXPixelFormat::B8G8R8A8UIntNormalized, WGC_POOL_BUFFERS, init_sz)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        let _ = session.SetIsBorderRequired(!hide_yellow_border);
        session.StartCapture()?;

        let last = texture(&device, (enc_w, enc_h), 0)?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        if device.CreateRenderTargetView(&last, None, Some(&mut rtv)).is_ok() {
            if let Some(rtv) = rtv {
                ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
        }
        let ring = RingPool::new(&device, (enc_w, enc_h))?;
        let blitter = VideoBlitter::new(&device, &ctx, (init_sz.Width as u32, init_sz.Height as u32), (enc_w as u32, enc_h as u32)).ok();

        let mut wgc = Self {
            device,
            ctx,
            _d3d_rt: d3d_rt,
            _item: item,
            pool,
            session,
            window_hwnd,
            monitor_rect,
            manager,
            size: (enc_w, enc_h),
            last,
            ring,
            blitter,
            content_size: (init_sz.Width as u32, init_sz.Height as u32),
            has_frame: false,
            last_fresh: Instant::now(),
            dxgi_fallback: None,
        };
        if !is_iconic {
            let deadline = Instant::now() + Duration::from_millis(350);
            while !wgc.has_frame && Instant::now() < deadline {
                if wgc.drain_latest() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(6));
            }
        }
        Ok(wgc)
    }

    unsafe fn is_stalled_foreground(&self) -> bool {
        let Some(hw) = self.window_hwnd else { return false };
        if self.last_fresh.elapsed() < Duration::from_millis(1200) {
            return false;
        }
        let h = hw as windows_sys::Win32::Foundation::HWND;
        windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(h) != 0
            && windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(h) == 0
            && windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() == h
    }

    /// Drains queued frames keeping `Direct3D11CaptureFrame` alive until after GPU copy,
    /// explicitly calling `.Close()` on every frame to eliminate pool starvation.
    /// Automatically engages DXGI monitor scanout fallback when a fullscreen foreground game stalls WGC.
    unsafe fn drain_latest(&mut self) -> bool {
        let mut newest_frame: Option<Direct3D11CaptureFrame> = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(prev) = newest_frame.replace(frame) {
                let _ = prev.Close();
            }
        }

        let iconic_now = self.window_hwnd.is_some_and(|hw| windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hw as _) != 0);
        let mut got = false;
        let mut newest_sz = self.content_size;

        if let Some(frame) = newest_frame {
            if let Ok(csz) = frame.ContentSize() {
                if csz.Width > 0 && csz.Height > 0 {
                    newest_sz = (csz.Width as u32, csz.Height as u32);
                }
            }
            let tiny_stub = self.window_hwnd.is_some() && self.size.0 >= 640 && (newest_sz.0 < 320 || newest_sz.1 < 200);
            if !iconic_now && !tiny_stub {
                if let Ok(surf) = frame.Surface() {
                    if let Ok(access) = surf.cast::<IDirect3DDxgiInterfaceAccess>() {
                        if let Ok(src) = access.GetInterface::<ID3D11Texture2D>() {
                            let mut desc = Default::default();
                            src.GetDesc(&mut desc);
                            let src_tiny = self.window_hwnd.is_some() && self.size.0 >= 640 && (desc.Width < 320 || desc.Height < 200);
                            if !src_tiny {
                                let same_size = desc.Width as i32 == self.size.0 && desc.Height as i32 == self.size.1;
                                if same_size {
                                    self.ctx.CopyResource(&self.last, &src);
                                    got = true;
                                } else {
                                    if self.blitter.is_none() {
                                        self.blitter = VideoBlitter::new(&self.device, &self.ctx, (desc.Width, desc.Height), (self.size.0 as u32, self.size.1 as u32)).ok();
                                    }
                                    if let Some(b) = self.blitter.as_mut() {
                                        if b.blit(&self.device, &self.ctx, &src, &self.last).is_ok() {
                                            got = true;
                                        }
                                    }
                                }
                                if got {
                                    self.has_frame = true;
                                    self.last_fresh = Instant::now();
                                    self.dxgi_fallback = None;
                                }
                            }
                        }
                    }
                }
            }
            let _ = frame.Close();
        }

        if got && newest_sz != self.content_size && newest_sz.0 >= 320 && newest_sz.1 >= 200 {
            self.content_size = newest_sz;
            let _ = self.pool.Recreate(
                &self._d3d_rt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                WGC_POOL_BUFFERS,
                SizeInt32 { Width: newest_sz.0 as i32, Height: newest_sz.1 as i32 },
            );
        }

        if !got && !iconic_now && self.is_stalled_foreground() {
            if self.dxgi_fallback.is_none() {
                self.dxgi_fallback = DxgiMonitorDup::new(&self.device, self.monitor_rect);
            }
            if let Some(fb) = self.dxgi_fallback.as_mut() {
                if fb.copy_latest(&self.device, &self.ctx, &self.last, self.size, &mut self.blitter) {
                    self.has_frame = true;
                    return true;
                }
            }
        }
        got
    }

    pub(super) unsafe fn grab(&mut self) -> Result<ID3D11Texture2D> {
        self.drain_latest();
        let t = self.ring.take();
        self.ctx.CopyResource(&t, &self.last);
        Ok(t)
    }
}

impl Drop for Wgc {
    fn drop(&mut self) {
        self.dxgi_fallback = None;
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
