//! Window sources use WGC exclusively. DXGI Desktop Duplication is reserved for
//! explicit display and area sources, never as a fallback for a lost window.
//! System audio comes from WASAPI loopback (see `screencraft_audio`), not from here.

mod wgc;
mod window;
pub use window::window_fit;

use crate::monitors::{self, Display};
use crate::pixels::crop_scale;
use crate::{even, CaptureRequest, Capturer, DisplayInfo, Event, Frame, Permissions, Sources, StartInfo, Target, WindowInfo};
use screencraft_audio::Clock;
use screencraft_core::project::Rect;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;

pub fn permissions() -> Permissions {
    Permissions { screen: true, input_monitoring: true, accessibility: true }
}

pub fn request_screen_access() -> bool {
    true
}

pub fn request_input_monitoring() -> bool {
    true
}

pub fn list_sources() -> Result<Sources, String> {
    let monitors = monitors::displays();
    let displays = monitors
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let (x, y, width, height) = d.logical();
            DisplayInfo {
                id: d.id,
                name: if d.is_primary { "Main Display".into() } else { format!("Display {}", i + 1) },
                x,
                y,
                width,
                height,
                scale: d.scale,
                is_main: d.is_primary,
            }
        })
        .collect();
    let windows = monitors::windows()
        .into_iter()
        .filter_map(|w| {
            let d = monitors.iter().find(|display| display.handle == w.monitor)?;
            let (x, y) = d.to_logical(w.phys.0 as f64, w.phys.1 as f64);
            let (width, height) = (w.phys.2 as f64 / d.scale, w.phys.3 as f64 / d.scale);
            Some(WindowInfo {
                id: w.hwnd.0 as usize as u32,
                title: w.title,
                app: w.app,
                x,
                y,
                width,
                height,
                minimized: w.minimized,
                active: w.active,
                process_id: Some(w.process_id),
                icon_rgba: w.icon_rgba,
            })
        })
        .collect();
    Ok(Sources { displays, windows })
}

#[derive(Default)]
pub struct PlatformCapturer {
    stop: Option<Arc<AtomicBool>>,
    thread: Option<JoinHandle<()>>,
}

struct Duplication {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

fn find_output(display: &Display) -> Result<(IDXGIAdapter1, IDXGIOutput), String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("DXGI: {e}"))?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(desc) = output.GetDesc() {
                    if desc.Monitor == display.handle {
                        return Ok((adapter, output));
                    }
                }
                o += 1;
            }
            a += 1;
        }
    }
    Err("the display is not reachable through DXGI (is it on another GPU or a remote session?)".into())
}

impl Duplication {
    fn new(display: &Display) -> Result<Self, String> {
        let (adapter, output) = find_output(display)?;
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            let base: IDXGIAdapter = adapter.cast().map_err(|e| e.to_string())?;
            D3D11CreateDevice(
                &base,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| format!("Direct3D: {e}"))?;
            let device = device.ok_or("Direct3D device")?;
            let ctx = ctx.ok_or("Direct3D context")?;
            let out1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
            let dup = out1.DuplicateOutput(&device).map_err(|e| format!("Desktop Duplication: {e}"))?;
            Ok(Self { device, ctx, dup, staging: None })
        }
    }

    /// Grab the next picture as a full-output BGRA image: (width, height, stride, pixels).
    /// `Ok(None)` = nothing new within the timeout.
    fn next(&mut self, timeout_ms: u32) -> Result<Option<(u32, u32, usize, Vec<u8>)>, windows::core::Error> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) => return Err(e),
            }
            let result = (|| -> Result<Option<(u32, u32, usize, Vec<u8>)>, windows::core::Error> {
                // Only the pointer moved: no new desktop picture.
                if info.LastPresentTime == 0 {
                    return Ok(None);
                }
                let tex: ID3D11Texture2D = res.as_ref().ok_or_else(windows::core::Error::empty)?.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                let need_new = !matches!(&self.staging, Some((_, w, h)) if *w == desc.Width && *h == desc.Height);
                if need_new {
                    let mut sd = desc;
                    sd.Usage = D3D11_USAGE_STAGING;
                    sd.BindFlags = 0;
                    sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    sd.MiscFlags = 0;
                    sd.MipLevels = 1;
                    sd.ArraySize = 1;
                    let mut st: Option<ID3D11Texture2D> = None;
                    self.device.CreateTexture2D(&sd, None, Some(&mut st))?;
                    self.staging = Some((st.ok_or_else(windows::core::Error::empty)?, desc.Width, desc.Height));
                }
                let staging = &self.staging.as_ref().unwrap().0;
                self.ctx.CopyResource(staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let stride = mapped.RowPitch as usize;
                let len = stride * desc.Height as usize;
                let data = std::slice::from_raw_parts(mapped.pData as *const u8, len).to_vec();
                self.ctx.Unmap(staging, 0);
                Ok(Some((desc.Width, desc.Height, stride, data)))
            })();
            let _ = self.dup.ReleaseFrame();
            result
        }
    }
}

fn resolve(req: &CaptureRequest) -> Result<(Display, crate::ScreenGeometry), String> {
    resolve_geometry(req, false)
}

fn resolve_geometry(req: &CaptureRequest, still: bool) -> Result<(Display, crate::ScreenGeometry), String> {
    // Resolve the display and the capture rectangle in that display's physical pixels.
    let (display, phys_crop): (Display, (i32, i32, i32, i32)) = match &req.target {
        Target::PrivateDesktop(_) => return Err("Private desktop frames cannot come from DXGI".into()),
        Target::Camera { .. } => return Err("the camera is recorded by the camera capturer".into()),
        Target::Display(id) => {
            let d = monitors::display(*id).ok_or("display not found")?;
            let p = d.phys;
            (d, (0, 0, p.2, p.3))
        }
        Target::Area { display, rect } => {
            let d = monitors::display(*display).ok_or("display not found")?;
            let (px, py) = d.to_physical(rect.x, rect.y);
            let (pw, ph) = (rect.width * d.scale, rect.height * d.scale);
            let (x, y) = ((px - f64::from(d.phys.0)).round(), (py - f64::from(d.phys.1)).round());
            let (w, h) = (pw.round(), ph.round());
            if !(x >= 0.0 && y >= 0.0 && w >= 2.0 && h >= 2.0 && x + w <= f64::from(d.phys.2) && y + h <= f64::from(d.phys.3)) {
                return Err("The capture area is outside this display. Select it again.".into());
            }
            (d, (x as i32, y as i32, w as i32, h as i32))
        }
        Target::Window(_) => return Err("Window capture cannot use desktop duplication".into()),
    };
    // Clamp to the output.
    let (ox, oy) = (phys_crop.0.max(0), phys_crop.1.max(0));
    let cw = phys_crop.0.saturating_add(phys_crop.2).min(display.phys.2) - ox;
    let ch = phys_crop.1.saturating_add(phys_crop.3).min(display.phys.3) - oy;
    if cw < 2 || ch < 2 {
        return Err("The selected source has no visible capture area on this display".into());
    }
    // An area can contain an odd number of pixels. Only the encoder needs even dimensions.
    let (cw, ch) = if still || matches!(req.target, Target::Area { .. }) { (cw as u32, ch as u32) } else { ((cw & !1) as u32, (ch & !1) as u32) };
    let scale = match req.max_long_side {
        Some(m) if m > 0 => (m as f64 / cw.max(ch) as f64).min(1.0),
        _ => 1.0,
    };
    let (out_w, out_h) = (even(cw as f64 * scale), even(ch as f64 * scale));
    let (lx, ly) = display.to_logical((display.phys.0 + ox) as f64, (display.phys.1 + oy) as f64);
    let bounds = Rect { x: lx, y: ly, width: cw as f64 / display.scale, height: ch as f64 / display.scale };
    Ok((display, crate::ScreenGeometry {
        bounds, display_id: Some(display.id), scale: display.scale, output: (out_w, out_h),
        physical_area: Some((ox as u32, oy as u32, cw, ch)),
    }))
}

/// A still uses the exact selected pixels, including odd widths and heights.
pub fn capture_still(req: &CaptureRequest) -> Result<Frame, String> {
    capture_still_with_info(req).map(|(frame, _)| frame)
}

/// Return geometry from the same capture as the pixels, including for a moving window.
pub fn capture_still_with_info(req: &CaptureRequest) -> Result<(Frame, StartInfo), String> {
    if let Target::Window(id) = req.target { return window::still(id); }
    if let Target::PrivateDesktop(source) = &req.target {
        let frame = source.still(None)?;
        let bounds = source.geometry(None)?.bounds;
        let info = StartInfo { width: frame.width, height: frame.height, bounds, display_id: None, source_pixels: None, provides_system_audio: false };
        return Ok((frame, info));
    }
    let (display, geometry) = resolve_geometry(req, true)?;
    let crop = geometry.physical_area.ok_or("Missing source rectangle")?;
    let mut dup = Duplication::new(&display)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some((w, h, stride, data)) = dup.next(100).map_err(|e| e.to_string())? {
            if crop.0 + crop.2 > w || crop.1 + crop.3 > h {
                return Err("The display changed during capture".into());
            }
            let bgra = crop_scale(&data, stride, crop, (crop.2, crop.3));
            let frame = Frame { width: crop.2, height: crop.3, bgra, pts_ns: 0 };
            let info = StartInfo {
                width: frame.width, height: frame.height, bounds: geometry.bounds, display_id: geometry.display_id,
                source_pixels: None, provides_system_audio: false,
            };
            return Ok((frame, info));
        }
    }
    Err("Timed out waiting for a desktop frame".into())
}

pub fn screen_geometry(req: &CaptureRequest) -> Result<crate::ScreenGeometry, String> {
    if let Target::Window(id) = req.target { return window::geometry(id, req.max_long_side); }
    if let Target::PrivateDesktop(source) = &req.target { return source.geometry(req.max_long_side); }
    resolve(req).map(|(_, geometry)| geometry)
}

impl Capturer for PlatformCapturer {
    fn start(&mut self, req: &CaptureRequest, clock: Clock, tx: SyncSender<Event>) -> Result<StartInfo, String> {
        if self.thread.is_some() {
            return Err("already capturing".into());
        }
        if let Target::Window(id) = req.target {
            let stop = Arc::new(AtomicBool::new(false));
            let (info, thread) = window::spawn(id, req, clock, tx, stop.clone())?;
            self.stop = Some(stop);
            self.thread = Some(thread);
            return Ok(info);
        }
        if let Target::PrivateDesktop(source) = &req.target {
            let stop = Arc::new(AtomicBool::new(false));
            let (info, thread) = source.spawn(req.max_long_side, req.fps, clock, tx, stop.clone())?;
            self.stop = Some(stop);
            self.thread = Some(thread);
            return Ok(info);
        }
        let (display, geometry) = resolve(req)?;
        let bounds = geometry.bounds;
        let (out_w, out_h) = geometry.output;
        let crop = geometry.physical_area.expect("resolved Windows display crop");
        let source_pixels = Some(crate::SourcePixels {
            window_id: None,
            window_bounds: None,
            scale: geometry.scale,
            area: Some(crop),
            display_origin: Some((display.phys.0, display.phys.1)),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();
        let (stop2, fps) = (stop.clone(), req.fps.clamp(10, 120));
        let thread = std::thread::Builder::new()
            .name("screencraft-dxgi".into())
            .spawn(move || {
                let mut dup = match Duplication::new(&display) {
                    Ok(d) => {
                        let _ = ready_tx.send(Ok(()));
                        d
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let min_gap = Duration::from_secs_f64(0.8 / fps as f64);
                let mut last_sent: Option<Instant> = None;
                let mut last_frame: Option<Vec<u8>> = None;
                while !stop2.load(Ordering::SeqCst) {
                    match dup.next(100) {
                        Ok(Some((w, h, stride, data))) => {
                            if crop.0 + crop.2 > w || crop.1 + crop.3 > h {
                                continue;
                            }
                            if let Some(t) = last_sent {
                                if t.elapsed() < min_gap {
                                    continue;
                                }
                            }
                            let bgra = crop_scale(&data, stride, crop, (out_w, out_h));
                            last_sent = Some(Instant::now());
                            last_frame = Some(bgra.clone());
                            let _ = tx.try_send(Event::Frame(Frame { width: out_w, height: out_h, bgra, pts_ns: clock.now_ns() }));
                        }
                        Ok(None) => {}
                        Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                            // Resolution change, secure desktop, fullscreen app: re-acquire.
                            std::thread::sleep(Duration::from_millis(100));
                            match Duplication::new(&display) {
                                Ok(d) => dup = d,
                                Err(_) => std::thread::sleep(Duration::from_millis(400)),
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Event::Ended(Some(format!("screen capture failed: {e}"))));
                            break;
                        }
                    }
                }
                let _ = last_frame;
            })
            .map_err(|e| e.to_string())?;
        ready_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "capture start timed out".to_string())??;
        self.stop = Some(stop);
        self.thread = Some(thread);
        Ok(StartInfo { width: out_w, height: out_h, bounds, display_id: Some(display.id), source_pixels, provides_system_audio: false })
    }

    fn stop(&mut self) {
        if let Some(s) = self.stop.take() {
            s.store(true, Ordering::SeqCst);
        }
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Drop for PlatformCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}
