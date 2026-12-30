//! A WGC source keeps its identity when it moves. Only the encoder canvas is fixed.

use super::wgc::Session;
use crate::monitors::{self, Display};
use crate::{
    even, pixels::crop_scale, CaptureRequest, Event, Frame, ScreenGeometry, SourcePixels, StartInfo,
};
use screencraft_audio::Clock;
use screencraft_core::project::Rect;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

const START_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(75);

/// (left, top, width, height) in the encoder canvas. Cursor projection and video
/// must use exactly the same rounding, even for an odd size or one-pixel margin.
pub fn window_fit(source: (u32, u32), output: (u32, u32)) -> (u32, u32, u32, u32) {
    let (w, h) = source;
    let (ow, oh) = output;
    if w == 0 || h == 0 || ow == 0 || oh == 0 {
        return (0, 0, 0, 0);
    }
    let scale = (ow as f64 / w as f64).min(oh as f64 / h as f64);
    let fw = ((w as f64 * scale).round() as u32).clamp(1, ow);
    let fh = ((h as f64 * scale).round() as u32).clamp(1, oh);
    ((ow - fw) / 2, (oh - fh) / 2, fw, fh)
}

fn fit_frame(mut frame: Frame, output: (u32, u32)) -> Frame {
    let source = (frame.width, frame.height);
    if source == output {
        return frame;
    }
    let (x, y, w, h) = window_fit(source, output);
    let (width, height) = output;
    let pixels = crop_scale(
        &frame.bgra,
        source.0 as usize * 4,
        (0, 0, source.0, source.1),
        (w, h),
    );
    frame.bgra = if (w, h) == output {
        pixels
    } else {
        let mut canvas = vec![0; width as usize * height as usize * 4];
        for alpha in canvas.iter_mut().skip(3).step_by(4) {
            *alpha = 255;
        }
        for (row, src) in pixels.chunks_exact(w as usize * 4).enumerate() {
            let offset = ((y as usize + row) * width as usize + x as usize) * 4;
            canvas[offset..offset + src.len()].copy_from_slice(src);
        }
        canvas
    };
    frame.width = width;
    frame.height = height;
    frame
}

fn encoded_size(w: u32, h: u32, cap: Option<u32>) -> (u32, u32) {
    let scale = cap.map_or(1.0, |limit| (limit as f64 / w.max(h) as f64).min(1.0));
    (even(w as f64 * scale), even(h as f64 * scale))
}

fn layout(
    d: Display,
    (left, top, w, h): (i32, i32, i32, i32),
    cap: Option<u32>,
) -> Result<ScreenGeometry, String> {
    if w < 2 || h < 2 {
        return Err("The selected window has no usable capture area".into());
    }
    let (x, y) = d.to_logical(left as f64, top as f64);
    let (dx, dy, dw, dh) = d.phys;
    let (ox, oy) = (left.saturating_sub(dx), top.saturating_sub(dy));
    // A window can straddle monitors or extend beyond the desktop. Do not clip
    // it or invent a display-local crop that a client could use to capture other apps.
    let inside = ox >= 0 && oy >= 0 && ox <= dw - w && oy <= dh - h;
    Ok(ScreenGeometry {
        bounds: Rect {
            x,
            y,
            width: w as f64 / d.scale,
            height: h as f64 / d.scale,
        },
        display_id: Some(d.id),
        scale: d.scale,
        output: encoded_size(w as u32, h as u32, cap),
        physical_area: inside.then_some((ox as u32, oy as u32, w as u32, h as u32)),
    })
}

fn hwnd(id: u32) -> HWND {
    HWND(id as usize as *mut _)
}

fn bounds(id: u32, pid: Option<u32>) -> Result<(Display, (i32, i32, i32, i32)), String> {
    let frame = monitors::window_status(id, pid)?
        .ok_or("The selected window is minimized. Restore it before capturing.")?;
    let display =
        monitors::display_of_window(hwnd(id)).ok_or("Cannot locate the selected window")?;
    Ok((display, frame))
}

pub(super) fn geometry(id: u32, cap: Option<u32>) -> Result<ScreenGeometry, String> {
    let (display, frame) = bounds(id, None)?;
    super::wgc::check_support()?;
    layout(display, frame, cap)
}

/// Acquire a real first frame before exposing a successful start to the UI or MCP.
/// The returned session stays on this MTA thread, including for a one-shot capture.
fn open(
    id: u32,
    pid: u32,
    cap: Option<u32>,
    still: bool,
) -> Result<(Session, StartInfo, Frame), String> {
    monitors::validate_window(id, Some(pid))?;
    let deadline = Instant::now() + START_TIMEOUT;
    let mut session = Session::new(id)?;
    let first = loop {
        if Instant::now() >= deadline {
            return Err("Windows Graphics Capture did not deliver a window frame".into());
        }
        if let Some(frame) = session.next(POLL)? {
            break frame;
        }
        monitors::validate_window(id, Some(pid))?;
    };
    let (display, rect) = bounds(id, Some(pid))?;
    let geometry = layout(display, rect, cap)?;
    let (width, height) = if still {
        (first.width, first.height)
    } else {
        encoded_size(first.width, first.height, cap)
    };
    let info = StartInfo {
        width,
        height,
        bounds: geometry.bounds,
        display_id: geometry.display_id,
        source_pixels: Some(SourcePixels {
            window_id: Some(id),
            window_bounds: Some((rect.0, rect.1, rect.2 as u32, rect.3 as u32)),
            scale: display.scale,
            area: geometry.physical_area,
            display_origin: Some((display.phys.0, display.phys.1)),
        }),
        provides_system_audio: false,
    };
    Ok((session, info, first))
}

pub(super) fn still(id: u32) -> Result<(Frame, StartInfo), String> {
    let pid = monitors::window_process(hwnd(id))?;
    let (tx, rx) = channel();
    thread::Builder::new()
        .name("screencraft-wgc-still".into())
        .spawn(move || {
            let result = open(id, pid, None, true).map(|(_, info, frame)| (frame, info));
            let _ = tx.send(result);
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(START_TIMEOUT + POLL)
        .map_err(|_| "Window screenshot timed out")?
}

pub(super) fn spawn(
    id: u32,
    req: &CaptureRequest,
    clock: Clock,
    tx: SyncSender<Event>,
    stop: Arc<AtomicBool>,
) -> Result<(StartInfo, JoinHandle<()>), String> {
    let pid = monitors::window_process(hwnd(id))?;
    let cap = req.max_long_side;
    let period = Duration::from_secs_f64(1.0 / req.fps.clamp(1, 120) as f64);
    let (ready, rx) = channel();
    let stopped = stop.clone();
    let worker = thread::Builder::new()
        .name("screencraft-wgc".into())
        .spawn(move || {
            let (mut session, info, first) = match open(id, pid, cap, false) {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            let output = (info.width, info.height);
            if ready.send(Ok(info)).is_err() {
                return;
            }
            let mut next = Some(first);
            let mut pending = None;
            while !stopped.load(Ordering::Acquire) {
                let start = Instant::now();
                let frame = match next
                    .take()
                    .map_or_else(|| session.next(POLL), |f| Ok(Some(f)))
                {
                    Ok(frame) => frame,
                    Err(error) => {
                        log::warn!(target: "screencraft", "Window capture ended: {error}");
                        break;
                    }
                };
                match monitors::window_status(id, Some(pid)) {
                    Err(error) => {
                        log::debug!(target: "screencraft", "Window unavailable: {error}");
                        break;
                    }
                    Ok(None) => {
                        // Minimized: retain the last accepted image. Do not send an
                        // iconic thumbnail or restore/activate the window.
                        pending = None;
                        thread::park_timeout(POLL);
                        continue;
                    }
                    Ok(Some(_)) => {}
                }
                if let Some(mut f) = frame {
                    f.pts_ns = clock.now_ns();
                    pending = Some(Event::Frame(fit_frame(f, output)));
                }
                // A static window may not generate another frame. Preserve its last
                // update across backpressure without blocking stop() on a full queue.
                let Some(event) = pending.take() else {
                    continue;
                };
                match tx.try_send(event) {
                    Ok(()) => {}
                    Err(TrySendError::Full(event)) => pending = Some(event),
                    Err(TrySendError::Disconnected(_)) => break,
                }
                if let Some(wait) = period.checked_sub(start.elapsed()) {
                    thread::park_timeout(wait);
                }
            }
            // Disconnecting the channel finalizes accepted frames. An error event
            // after startup would abort the muxer and discard the recording.
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(START_TIMEOUT + POLL) {
        Ok(result) => result.map(|info| (info, worker)),
        Err(_) => {
            stop.store(true, Ordering::Release);
            Err("Window capture start timed out".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> Display {
        Display {
            id: 2,
            handle: Default::default(),
            phys: (-1600, 0, 1600, 900),
            scale: 1.25,
            is_primary: false,
        }
    }

    #[test]
    fn spanning_or_offscreen_window_is_never_clipped_to_monitor() {
        let g = layout(monitor(), (-300, -20, 1000, 501), Some(800)).unwrap();
        assert_eq!(g.physical_area, None);
        assert_eq!(
            (g.bounds.x, g.bounds.y, g.bounds.width),
            (-240., -16., 800.)
        );
        assert_eq!(g.output, (800, 400));
        let moved = layout(monitor(), (-1350, 40, 1000, 501), None).unwrap();
        assert_eq!(moved.physical_area, Some((250, 40, 1000, 501)));
        assert_eq!(moved.output, (1000, 500));
        assert!(layout(monitor(), (0, 0, 0, 0), None).is_err());
    }

    #[test]
    fn resize_preserves_aspect_on_an_opaque_fixed_canvas() {
        let pixel = [10, 20, 30, 255];
        let frame = Frame {
            width: 3,
            height: 3,
            bgra: pixel.repeat(9),
            pts_ns: 777,
        };
        let out = fit_frame(frame, (8, 4));
        assert_eq!((out.width, out.height, out.pts_ns), (8, 4, 777));
        assert_eq!(out.bgra.len(), 8 * 4 * 4);
        for row in out.bgra.chunks_exact(32) {
            assert_eq!(row[0..8], [0, 0, 0, 255].repeat(2));
            assert_eq!(row[8..24], pixel.repeat(4));
            assert_eq!(row[24..32], [0, 0, 0, 255].repeat(2));
        }
        assert_eq!(window_fit((12, 3), (8, 8)), (0, 3, 8, 2));
        assert_eq!(window_fit((1, 2000), (6, 6)), (2, 0, 1, 6));
    }

    #[test]
    fn window_never_routes_to_desktop_duplication() {
        let req = CaptureRequest {
            target: crate::Target::Window(0),
            fps: 30,
            max_long_side: None,
            system_audio: false,
        };
        for still in [true, false] {
            assert!(super::super::resolve_geometry(&req, still).is_err());
        }
    }
}
