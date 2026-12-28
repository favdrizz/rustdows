//! Screen recording via Windows.Graphics.Capture (`CreateForWindow` / `CreateForMonitor`):
//! captures an isolated application/game window (no overlap bleed from windows above it) or full monitor
//! straight into D3D11 textures + a 6-surface ring pool + BT.709 VideoProcessor scaler. Zero DLL injection.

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
            Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D},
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
        show_cursor: bool,
        hide_yellow_border: bool,
    ) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = match target {
            WgcTarget::Window(hw) => interop.CreateForWindow(HWND(hw as *mut _))?,
            WgcTarget::Monitor(hm) => interop.CreateForMonitor(HMONITOR(hm as *mut _))?,
        };
        let sz = item.Size()?;
        let (enc_w, enc_h) = plan::video_size(sz.Width.max(plan::MIN_SIDE), sz.Height.max(plan::MIN_SIDE));
        let (device, ctx) = create_device(None).ok_or_else(windows::core::Error::empty)?;
        let manager = mf.device_manager(&device)?;
        let dxgi: IDXGIDevice = device.cast()?;
        let rt_insp = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
        let d3d_rt: IDirect3DDevice = rt_insp.cast()?;
        let init_sz = SizeInt32 { Width: sz.Width.max(2), Height: sz.Height.max(2) };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d_rt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, init_sz)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        let _ = session.SetIsBorderRequired(!hide_yellow_border);
        session.StartCapture()?;

        let last = texture(&device, (enc_w, enc_h), 0)?;
        let ring = RingPool::new(&device, (enc_w, enc_h))?;
        let blitter = VideoBlitter::new(&device, &ctx, (init_sz.Width as u32, init_sz.Height as u32), (enc_w as u32, enc_h as u32)).ok();

        let mut wgc = Self {
            device,
            ctx,
            _d3d_rt: d3d_rt,
            _item: item,
            pool,
            session,
            manager,
            size: (enc_w, enc_h),
            last,
            ring,
            blitter,
            content_size: (init_sz.Width as u32, init_sz.Height as u32),
            has_frame: false,
        };
        // Wait briefly for the first composed frame so minimized/black starts are avoided.
        let deadline = Instant::now() + Duration::from_millis(650);
        while !wgc.has_frame && Instant::now() < deadline {
            if wgc.drain_latest() {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(wgc)
    }

    /// Drains all queued capture frames keeping only the newest frame (minimum latency at 120/180 FPS).
    /// Automatically recreates the frame pool when the target window resizes without disturbing the MP4 stream.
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
        if let Some(surf) = newest_surf {
            if let Ok(access) = surf.cast::<IDirect3DDxgiInterfaceAccess>() {
                if let Ok(src) = access.GetInterface::<ID3D11Texture2D>() {
                    let mut desc = Default::default();
                    src.GetDesc(&mut desc);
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
        if newest_sz != self.content_size && newest_sz.0 >= 2 && newest_sz.1 >= 2 {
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
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
