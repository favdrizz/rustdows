//! Screen recording via Windows.Graphics.Capture (`CreateForWindow` / `CreateForMonitor`).
//! Alt+Tab safe: minimized/iconic games always lock the encoder canvas to the native monitor size
//! and hold the last crisp frame during Alt+Tab instead of shrinking the pool to a `160x28` stub.

use super::{gpu::{RingPool, VideoBlitter, create_device, texture}, mp4::Mf, plan};
use std::time::{Duration, Instant};
use windows::{
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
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
    pub(super) manager: IMFDXGIDeviceManager,
    pub(super) size: (i32, i32),
    last: ID3D11Texture2D,
    ring: RingPool,
    blitter: Option<VideoBlitter>,
    content_size: (u32, u32),
    has_frame: bool,
}

impl Wgc {
    pub(super) fn supported() -> bool {
        GraphicsCaptureSession::IsSupported().unwrap_or(false)
    }

    pub(super) unsafe fn open(
        mf: &Mf,
        target: WgcTarget,
        monitor_size: (i32, i32),
        show_cursor: bool,
        hide_yellow_border: bool,
    ) -> Result<Self> {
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

        let (device, ctx) = create_device(None).ok_or_else(windows::core::Error::empty)?;
        let manager = mf.device_manager(&device)?;
        let dxgi: IDXGIDevice = device.cast()?;
        let rt_insp = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
        let d3d_rt: IDirect3DDevice = rt_insp.cast()?;
        let init_sz = if is_iconic || sz.Width < 320 || sz.Height < 200 {
            SizeInt32 { Width: enc_w, Height: enc_h }
        } else {
            SizeInt32 { Width: sz.Width.max(2), Height: sz.Height.max(2) }
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d_rt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, init_sz)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        let _ = session.SetIsBorderRequired(!hide_yellow_border);
        session.StartCapture()?;

        let last = texture(&device, (enc_w, enc_h), 0)?;
        // Clear initial canvas so starting while a game is Alt-Tabbed shows clean black, not VRAM garbage.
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
            manager,
            size: (enc_w, enc_h),
            last,
            ring,
            blitter,
            content_size: (init_sz.Width as u32, init_sz.Height as u32),
            has_frame: false,
        };
        if !is_iconic {
            let deadline = Instant::now() + Duration::from_millis(450);
            while !wgc.has_frame && Instant::now() < deadline {
                if wgc.drain_latest() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        Ok(wgc)
    }

    /// Drains queued frames keeping only the newest frame. While a captured game is minimized / Alt-Tabbed,
    /// drains frames to keep WGC healthy but ignores `160x28` iconic stubs so the last crisp frame holds steady.
    unsafe fn drain_latest(&mut self) -> bool {
        let mut got = false;
        let mut newest_surf = None;
        let mut newest_sz = self.content_size;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Ok(csz) = frame.ContentSize() {
                if csz.Width > 0 && csz.Height > 0 {
                    newest_sz = (csz.Width as u32, csz.Height as u32);
                }
            }
            if let Ok(surf) = frame.Surface() {
                newest_surf = Some(surf);
                got = true;
            }
        }
        let iconic_now = self.window_hwnd.is_some_and(|hw| windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hw as _) != 0);
        let tiny_stub = self.window_hwnd.is_some() && self.size.0 >= 640 && (newest_sz.0 < 320 || newest_sz.1 < 200);
        if iconic_now || tiny_stub {
            return false;
        }
        if let Some(surf) = newest_surf {
            if let Ok(access) = surf.cast::<IDirect3DDxgiInterfaceAccess>() {
                if let Ok(src) = access.GetInterface::<ID3D11Texture2D>() {
                    let mut desc = Default::default();
                    src.GetDesc(&mut desc);
                    let src_tiny = self.window_hwnd.is_some() && self.size.0 >= 640 && (desc.Width < 320 || desc.Height < 200);
                    if !src_tiny {
                        let same_size = desc.Width as i32 == self.size.0 && desc.Height as i32 == self.size.1;
                        if same_size {
                            self.ctx.CopyResource(&self.last, &src);
                        } else if let Some(b) = self.blitter.as_mut() {
                            let _ = b.blit(&self.device, &self.ctx, &src, &self.last);
                        }
                        self.has_frame = true;
                    }
                }
            }
        }
        if newest_sz != self.content_size && newest_sz.0 >= 320 && newest_sz.1 >= 200 {
            self.content_size = newest_sz;
            let _ = self.pool.Recreate(
                &self._d3d_rt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                SizeInt32 { Width: newest_sz.0 as i32, Height: newest_sz.1 as i32 },
            );
        }
        got
    }

    pub(super) unsafe fn grab(&mut self) -> Result<ID3D11Texture2D> {
        self.drain_latest();
        let t = self.ring.take();
        self.ctx.CopyResource(&t, &self.last);
        Ok(t)
    }

    pub(super) unsafe fn grab_if_new(&mut self, force: bool) -> Result<Option<ID3D11Texture2D>> {
        let fresh = self.drain_latest();
        if !fresh && !force {
            return Ok(None);
        }
        let t = self.ring.take();
        self.ctx.CopyResource(&t, &self.last);
        Ok(Some(t))
    }
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
