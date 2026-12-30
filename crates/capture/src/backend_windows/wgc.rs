//! A single HWND captured by Windows.Graphics.Capture on the recording worker.
//! Free-threaded callbacks only wake the worker. They never hold a frame or touch D3D.

use crate::Frame;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{factory, Error, IInspectable, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{
    Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice, DXGI_ERROR_WAS_STILL_DRAWING,
};
use windows::Win32::System::WinRT::{
    Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
    Graphics::Capture::IGraphicsCaptureItemInterop,
    RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

fn fits_surface(size: SizeInt32, width: u32, height: u32) -> bool {
    size.Width > 0 && size.Height > 0 && size.Width as u32 <= width && size.Height as u32 <= height
}

fn wgc(error: Error) -> String {
    format!("Windows Graphics Capture: {error}")
}

/// Probe capability without creating a capture item, graphics device, or session.
pub(super) fn check_support() -> Result<(), String> {
    if !GraphicsCaptureSession::IsSupported().map_err(wgc)? {
        return Err(
            "Windows Graphics Capture is unavailable in this session. Window capture cannot start."
                .into(),
        );
    }
    Ok(())
}

// RoUninitialize must run on the initializing thread, after all WinRT objects drop.
struct Apartment(PhantomData<*mut ()>);

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub(super) struct Session {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    capture: GraphicsCaptureSession,
    size: SizeInt32,
    closed: Arc<AtomicBool>,
    wake: Receiver<()>,
    on_closed: Option<i64>,
    on_frame: Option<i64>,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    staging: Option<ID3D11Texture2D>,
    pending: bool,
    _apartment: Apartment,
}

impl Session {
    pub(super) fn new(id: u32) -> Result<Self, String> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(wgc)?;
        let apartment = Apartment(PhantomData);
        check_support()?;
        let hwnd = HWND(id as usize as *mut _);
        let item: GraphicsCaptureItem = unsafe {
            factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .and_then(|interop| interop.CreateForWindow(hwnd))
        }
        .map_err(|e| format!("Cannot capture the selected window: {e}"))?;
        let size = item.Size().map_err(wgc)?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err("The selected window has no capture area".into());
        }
        let (device, context, winrt) = create_device(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|_| create_device(D3D_DRIVER_TYPE_WARP))
            .map_err(|e| format!("Cannot create a window capture device: {e}"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, FORMAT, BUFFERS, size)
            .map_err(wgc)?;
        let capture = pool.CreateCaptureSession(&item).map_err(wgc)?;
        let (tx, wake) = sync_channel(BUFFERS as usize);
        let closed = Arc::new(AtomicBool::new(false));
        let mut session = Self {
            item,
            pool,
            capture,
            size,
            closed: closed.clone(),
            wake,
            on_closed: None,
            on_frame: None,
            device,
            context,
            winrt,
            staging: None,
            pending: false,
            _apartment: apartment,
        };
        // Keep the system's capture border. The editor draws the cursor from input events.
        session
            .capture
            .SetIsCursorCaptureEnabled(false)
            .map_err(|e| {
                format!("Window capture requires Windows support for disabling cursor capture: {e}")
            })?;
        let frames = tx.clone();
        let arrived =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let _ = frames.try_send(());
                Ok(())
            });
        let ended = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            // A full wake queue must never hide revocation.
            closed.store(true, Ordering::Release);
            let _ = tx.try_send(());
            Ok(())
        });
        session.on_closed = Some(session.item.Closed(&ended).map_err(wgc)?);
        session.on_frame = Some(session.pool.FrameArrived(&arrived).map_err(wgc)?);
        session.capture.StartCapture().map_err(wgc)?;
        session.check_open()?;
        Ok(session)
    }

    fn check_open(&self) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("The captured window closed or sharing was stopped".into());
        }
        Ok(())
    }

    pub(super) fn next(&mut self, timeout: Duration) -> Result<Option<Frame>, String> {
        let start = Instant::now();
        self.check_open()?;
        if !self.pending {
            match self.wake.recv_timeout(timeout) {
                Ok(()) => self.check_open()?,
                Err(RecvTimeoutError::Timeout) => {
                    // A removed device can stop producing FrameArrived altogether.
                    unsafe { self.device.GetDeviceRemovedReason() }.map_err(wgc)?;
                    self.check_open()?;
                    return Ok(None);
                }
                Err(RecvTimeoutError::Disconnected) => return Err("Window capture ended".into()),
            }
            let mut frame = match self.pool.TryGetNextFrame() {
                Ok(frame) => frame,
                // Recreate discards queued frames. windows-rs maps a successful null
                // interface result to Error::empty(), unlike a failed HRESULT.
                Err(e) if e.code() == Error::empty().code() => return Ok(None),
                Err(e) => return Err(wgc(e)),
            };
            // Read only the newest queued picture when the producer outruns
            // the requested FPS. Bound the drain even under continuous redraw.
            for _ in 1..BUFFERS {
                if self.wake.try_recv().is_err() {
                    break;
                }
                self.check_open()?;
                match self.pool.TryGetNextFrame() {
                    Ok(newer) => {
                        frame.Close().map_err(wgc)?;
                        frame = newer;
                    }
                    Err(e) if e.code() == Error::empty().code() => break,
                    Err(e) => return Err(wgc(e)),
                }
            }
            let result = self.queue_copy(&frame);
            let close = frame.Close();
            drop(frame);
            close.map_err(wgc)?;
            let Some(size) = result? else {
                return Ok(None);
            };
            if size != self.size {
                // On growth the old surface can contain only a clipped image. Return
                // every reference to the pool before requesting the new dimensions.
                if size.Width > 0 && size.Height > 0 {
                    log::debug!(target: "screencraft", "Resizing WGC pool to {}x{}", size.Width, size.Height);
                    self.staging = None;
                    // Pending notifications belong to the old pool.
                    for _ in 0..BUFFERS {
                        let _ = self.wake.try_recv();
                    }
                    self.pool
                        .Recreate(&self.winrt, FORMAT, BUFFERS, size)
                        .map_err(|e| format!("Cannot resize the WGC frame pool: {e}"))?;
                    self.size = size;
                }
                return Ok(None);
            }
            self.pending = true;
        }

        // Preserve the copy across timeouts even if a static window sends no more frames.
        let staging = self
            .staging
            .as_ref()
            .ok_or("Missing window capture texture")?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        loop {
            self.check_open()?;
            let result = unsafe {
                self.context.Map(
                    staging,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut mapped),
                )
            };
            match result {
                Ok(()) => break,
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    let remaining = timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Ok(None);
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(1)));
                }
                Err(e) => return Err(wgc(e)),
            }
        }
        let result = unsafe { copy_rows(&mapped, self.size) };
        unsafe { self.context.Unmap(staging, 0) };
        self.pending = false;
        self.check_open()?;
        result.map(Some)
    }

    fn queue_copy(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Option<SizeInt32>, String> {
        let size = frame.ContentSize().map_err(wgc)?;
        if size != self.size {
            return Ok(Some(size));
        }
        let surface: IDirect3DDxgiInterfaceAccess =
            frame.Surface().and_then(|s| s.cast()).map_err(wgc)?;
        let source: ID3D11Texture2D = unsafe { surface.GetInterface() }.map_err(wgc)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        let (width, height) = (size.Width as u32, size.Height as u32);
        // Even after Recreate, WGC can deliver an old surface tagged with
        // the new ContentSize. Wait for a complete image before copying it.
        if !fits_surface(size, desc.Width, desc.Height) {
            return Ok(None);
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1 {
            return Err(format!(
                "Unexpected WGC surface {}x{} for {width}x{height}, format {}, samples {}",
                desc.Width, desc.Height, desc.Format.0, desc.SampleDesc.Count
            ));
        }
        if self.staging.is_none() {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: desc.SampleDesc,
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            unsafe {
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut self.staging))
            }
            .map_err(wgc)?;
        }
        let staging = self
            .staging
            .as_ref()
            .ok_or("Missing window capture texture")?;
        // Only ContentSize is defined, even when the underlying surface is larger.
        let area = D3D11_BOX {
            right: width,
            bottom: height,
            back: 1,
            ..Default::default()
        };
        unsafe {
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &source, 0, Some(&area));
            self.context.Flush();
        }
        Ok(Some(size))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(token) = self.on_frame {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        if let Some(token) = self.on_closed {
            let _ = self.item.RemoveClosed(token);
        }
        let _ = self.capture.Close();
        let _ = self.pool.Close();
        let _ = self.winrt.Close();
    }
}

fn create_device(
    driver: D3D_DRIVER_TYPE,
) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(Error::empty)?;
        let context = device.GetImmediateContext()?;
        // The free-threaded frame pool shares this device with the reader.
        let _ = context
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        Ok((device, context, winrt))
    }
}

/// # Safety
/// For valid dimensions and pitch, each row must be readable for `width * 4` bytes.
unsafe fn copy_rows(mapped: &D3D11_MAPPED_SUBRESOURCE, size: SizeInt32) -> Result<Frame, String> {
    if size.Width <= 0 || size.Height <= 0 {
        return Err("Invalid window capture dimensions".into());
    }
    let (width, height) = (size.Width as u32, size.Height as u32);
    let row = (width as usize)
        .checked_mul(4)
        .ok_or("Window capture row too wide")?;
    let stride = mapped.RowPitch as usize;
    if mapped.pData.is_null() || stride < row || stride > isize::MAX as usize / height as usize {
        return Err("Invalid window capture row pitch".into());
    }
    let mut bgra = Vec::new();
    bgra.try_reserve_exact(row * height as usize)
        .map_err(|e| format!("Window capture buffer: {e}"))?;
    for y in 0..height as usize {
        // Padding at the end of each mapped row need not be initialized.
        let src = unsafe { mapped.pData.cast::<u8>().add(y * stride) };
        bgra.extend_from_slice(unsafe { std::slice::from_raw_parts(src, row) });
    }
    Ok(Frame {
        width,
        height,
        bgra,
        pts_ns: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_skips_clipped_surfaces_in_either_dimension() {
        let size = SizeInt32 {
            Width: 152,
            Height: 190,
        };
        assert!(!fits_surface(size, 192, 108));
        assert!(!fits_surface(size, 151, 192));
        assert!(fits_surface(size, 152, 190));
        assert!(fits_surface(size, 192, 192));
    }

    #[test]
    fn readback_preserves_bgra_without_row_padding() {
        // No padding is allocated after the final row.
        let mut pixels = [1u8, 2, 3, 4, 99, 99, 99, 99, 5, 6, 7, 8];
        let mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: pixels.as_mut_ptr().cast(),
            RowPitch: 8,
            ..Default::default()
        };
        let frame = unsafe {
            copy_rows(
                &mapped,
                SizeInt32 {
                    Width: 1,
                    Height: 2,
                },
            )
        }
        .unwrap();
        assert_eq!((frame.width, frame.height, frame.pts_ns), (1, 2, 0));
        assert_eq!(frame.bgra, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn readback_rejects_short_pitch() {
        let mut pixels = [0u8; 8];
        let mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: pixels.as_mut_ptr().cast(),
            RowPitch: 4,
            ..Default::default()
        };
        assert!(unsafe {
            copy_rows(
                &mapped,
                SizeInt32 {
                    Width: 2,
                    Height: 1,
                },
            )
        }
        .is_err());
    }
}
