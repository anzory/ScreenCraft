//! Optional overlays for captured frames. The original BGRA buffer is never modified.

use screencraft_capture::{
    camera::{CamFrame, CameraHub},
    Frame, StartInfo,
};
use std::sync::Arc;

#[cfg(any(windows, test))]
use screencraft_core::project::Rect;

pub(crate) struct Overlay {
    camera: Option<Arc<CameraHub>>,
    #[cfg(windows)]
    pointer: Option<PointerOverlay>,
}

impl Overlay {
    /// Camera-only capture has no screen overlays. On platforms where a screen source can
    /// also have no display_id, the caller must omit the camera hub for camera-only targets.
    pub(crate) fn new(
        info: &StartInfo,
        cursor: bool,
        clicks: bool,
        camera: Option<Arc<CameraHub>>,
    ) -> Self {
        #[cfg(windows)]
        let camera = camera.filter(|_| info.display_id.is_some());
        #[cfg(windows)]
        let pointer = if cursor || clicks {
            PointerOverlay::new(info, cursor, clicks)
        } else {
            None
        };
        #[cfg(not(windows))]
        let _ = (info, cursor, clicks);
        Self {
            camera,
            #[cfg(windows)]
            pointer,
        }
    }

    /// Composites only enabled, available overlays. Returns None if there is nothing to draw.
    pub(crate) fn apply(&mut self, frame: &Frame) -> Option<Vec<u8>> {
        if !valid_pixels(frame.width, frame.height, 4, frame.bgra.len()) {
            return None;
        }
        let camera = self
            .camera
            .as_ref()
            .and_then(|hub| hub.latest())
            .filter(|f| valid_pixels(f.width, f.height, 3, f.rgb.len()));
        let bubble = camera
            .as_ref()
            .and_then(|_| Bubble::new(frame.width, frame.height));
        #[cfg(windows)]
        let pointer = self
            .pointer
            .as_mut()
            .and_then(|p| p.sample(frame.width, frame.height));
        #[cfg(not(windows))]
        let pointer: Option<PointerSample> = None;
        if bubble.is_none() && pointer.is_none() {
            return None;
        }
        let mut pixels = frame.bgra.clone();
        let mut canvas = Canvas {
            pixels: &mut pixels,
            width: frame.width as i32,
            height: frame.height as i32,
        };
        if let (Some(bubble), Some(camera)) = (bubble, camera) {
            bubble.draw(&mut canvas, &camera);
        }
        if let Some(pointer) = pointer {
            pointer.draw(&mut canvas);
        }
        Some(pixels)
    }
}

fn valid_pixels(width: u32, height: u32, channels: usize, len: usize) -> bool {
    width > 0
        && height > 0
        && width <= i32::MAX as u32
        && height <= i32::MAX as u32
        && (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(channels))
            == Some(len)
}

struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: i32,
    height: i32,
}

impl Canvas<'_> {
    fn paint(&mut self, x: i32, y: i32, bgr: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height || alpha <= 0.0 {
            return;
        }
        let index = (y as usize * self.width as usize + x as usize) * 4;
        let pixel = &mut self.pixels[index..index + 4];
        for channel in 0..3 {
            pixel[channel] =
                (pixel[channel] as f32 * (1.0 - alpha) + bgr[channel] as f32 * alpha).round() as u8;
        }
        pixel[3] = (pixel[3] as f32 * (1.0 - alpha) + 255.0 * alpha).round() as u8;
    }
}

struct Bubble {
    left: i32,
    top: i32,
    diameter: i32,
}

impl Bubble {
    fn new(width: u32, height: u32) -> Option<Self> {
        let short_side = width.min(height) as f32;
        let margin = (short_side * 0.025).round().max(2.0) as i32;
        let diameter = (short_side * 0.25).round() as i32;
        if diameter < 4 || diameter + 2 * margin > width.min(height) as i32 {
            return None;
        }
        Some(Self {
            left: width as i32 - margin - diameter,
            top: height as i32 - margin - diameter,
            diameter,
        })
    }

    fn draw(&self, canvas: &mut Canvas<'_>, camera: &CamFrame) {
        let radius = self.diameter as f32 * 0.5;
        let border = (self.diameter as f32 * 0.025).max(1.0);
        let inner = radius - border;
        let crop = camera.width.min(camera.height) as f32;
        let crop_x = (camera.width as f32 - crop) * 0.5;
        let crop_y = (camera.height as f32 - crop) * 0.5;
        for y in 0..self.diameter {
            for x in 0..self.diameter {
                let dx = x as f32 + 0.5 - radius;
                let dy = y as f32 + 0.5 - radius;
                let distance = dx.hypot(dy);
                let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let (px, py) = (self.left + x, self.top + y);
                canvas.paint(px, py, [245, 245, 245], coverage);
                let image_coverage = (inner + 0.5 - distance).clamp(0.0, 1.0);
                if image_coverage > 0.0 {
                    let sx = crop_x + (dx / (2.0 * inner) + 0.5) * crop - 0.5;
                    let sy = crop_y + (dy / (2.0 * inner) + 0.5) * crop - 0.5;
                    canvas.paint(px, py, sample_camera(camera, sx, sy), image_coverage);
                }
            }
        }
    }
}

/// Bilinear sample of the packed RGB camera image, returned in the canvas's BGR order.
fn sample_camera(camera: &CamFrame, x: f32, y: f32) -> [u8; 3] {
    let x = x.clamp(0.0, camera.width as f32 - 1.0);
    let y = y.clamp(0.0, camera.height as f32 - 1.0);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = (
        (x0 + 1).min(camera.width as usize - 1),
        (y0 + 1).min(camera.height as usize - 1),
    );
    let (tx, ty) = (x - x0 as f32, y - y0 as f32);
    let rgb =
        |x: usize, y: usize, c: usize| camera.rgb[(y * camera.width as usize + x) * 3 + c] as f32;
    std::array::from_fn(|bgr| {
        let c = 2 - bgr;
        let top = rgb(x0, y0, c) * (1.0 - tx) + rgb(x1, y0, c) * tx;
        let bottom = rgb(x0, y1, c) * (1.0 - tx) + rgb(x1, y1, c) * tx;
        (top * (1.0 - ty) + bottom * ty).round() as u8
    })
}

/// Map a physical desktop point into the actual captured pixel dimensions.
#[cfg(any(windows, test))]
fn map_point(bounds: Rect, point: (f64, f64), width: u32, height: u32) -> Option<(i32, i32)> {
    let x = (point.0 - bounds.x) / bounds.width;
    let y = (point.1 - bounds.y) / bounds.height;
    if bounds.width <= 0.0
        || bounds.height <= 0.0
        || !bounds.width.is_finite()
        || !bounds.height.is_finite()
        || !(0.0..1.0).contains(&x)
        || !(0.0..1.0).contains(&y)
        || width == 0
        || height == 0
    {
        return None;
    }
    Some((
        (x * f64::from(width)).floor().min(f64::from(width - 1)) as i32,
        (y * f64::from(height)).floor().min(f64::from(height - 1)) as i32,
    ))
}

struct PointerSample {
    cursor: Option<(i32, i32)>,
    click: Option<ClickSample>,
}

struct ClickSample {
    point: (i32, i32),
    color: [u8; 3],
    opacity: f32,
}

impl PointerSample {
    fn draw(&self, canvas: &mut Canvas<'_>) {
        let scale = (canvas.width.min(canvas.height) as f32 / 600.0).clamp(1.0, 3.0);
        if let Some(click) = &self.click {
            let radius = scale * 12.0;
            let stroke = scale * 2.0;
            let extent = (radius + stroke).ceil() as i32;
            for dy in -extent..=extent {
                for dx in -extent..=extent {
                    let distance = (dx as f32).hypot(dy as f32);
                    let coverage = (stroke * 0.5 + 0.5 - (distance - radius).abs()).clamp(0.0, 1.0);
                    canvas.paint(
                        click.point.0.saturating_add(dx),
                        click.point.1.saturating_add(dy),
                        click.color,
                        click.opacity * coverage,
                    );
                }
            }
        }
        if let Some((x, y)) = self.cursor {
            draw_cursor(canvas, x, y, scale);
        }
    }
}

/// A pointer with the hotspot at its top-left, and a high-contrast border.
fn draw_cursor(canvas: &mut Canvas<'_>, x: i32, y: i32, scale: f32) {
    const GLYPH: &[&[u8]] = &[
        b"X",
        b"XX",
        b"XoX",
        b"XooX",
        b"XoooX",
        b"XooooX",
        b"XoooooX",
        b"XooooooX",
        b"XoooooooX",
        b"XooooooooX",
        b"XooooXXXXX",
        b"XooXoX",
        b"XoX XoX",
        b"XX  XoX",
        b"     XoX",
        b"     XXX",
    ];
    for dy in 0..(GLYPH.len() as f32 * scale).ceil() as i32 {
        let Some(row) = GLYPH.get((dy as f32 / scale).floor() as usize) else {
            continue;
        };
        for dx in 0..(row.len() as f32 * scale).ceil() as i32 {
            let color = match row.get((dx as f32 / scale).floor() as usize) {
                Some(b'X') => [20, 20, 20],
                Some(b'o') => [255, 255, 255],
                _ => continue,
            };
            canvas.paint(x.saturating_add(dx), y.saturating_add(dy), color, 1.0);
        }
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum PointerSource {
    Fixed(Rect),
    Window(screencraft_capture::input::WindowTarget),
}

#[cfg(windows)]
impl PointerSource {
    fn initial_buttons(self) -> u8 {
        // A button already down when the pointer first enters a window can
        // belong to a drag that started over another application.
        match self {
            Self::Window(_) => 0b111,
            Self::Fixed(_) => 0,
        }
    }
}

#[cfg(windows)]
struct PointerOverlay {
    source: PointerSource,
    cursor: bool,
    clicks: bool,
    buttons: u8,
    pulse: Option<((i32, i32), [u8; 3], std::time::Instant)>,
}

#[cfg(windows)]
impl PointerOverlay {
    fn new(info: &StartInfo, cursor: bool, clicks: bool) -> Option<Self> {
        let source = if let Some(id) = info.source_pixels.and_then(|p| p.window_id) {
            // Never project a cursor onto the initial desktop rectangle when the
            // selected window has moved, is covered or cannot be identified.
            PointerSource::Window(screencraft_capture::input::WindowTarget::new(id)?)
        } else {
            let display = screencraft_capture::monitors::display(Some(info.display_id?))?;
            PointerSource::Fixed(physical_bounds(&display, info.bounds))
        };
        Some(Self {
            source,
            cursor,
            clicks,
            buttons: source.initial_buttons(),
            pulse: None,
        })
    }

    fn sample(&mut self, width: u32, height: u32) -> Option<PointerSample> {
        use windows_sys::Win32::{
            Foundation::POINT,
            UI::{
                Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON},
                WindowsAndMessaging::{GetCursorPos, GetPhysicalCursorPos},
            },
        };
        let mut point = POINT { x: 0, y: 0 };
        let position = match self.source {
            PointerSource::Fixed(bounds) if unsafe { GetCursorPos(&mut point) } != 0 => {
                map_point(bounds, (point.x as f64, point.y as f64), width, height)
            }
            PointerSource::Window(target) if unsafe { GetPhysicalCursorPos(&mut point) } != 0 => {
                target.project_cursor((width, height), point.x, point.y)
                    .map(|(x, y)| (x.floor() as i32, y.floor() as i32))
            }
            _ => None,
        };
        let Some(position) = position else {
            self.pulse = None;
            self.buttons = self.source.initial_buttons();
            return None;
        };
        let cursor = self.cursor.then_some(position);
        let mut click = None;
        if self.clicks {
            let down = |key| unsafe { GetAsyncKeyState(key as i32) } < 0;
            // Read only the current state of the three mouse buttons. No keyboard polling,
            // low-bit "pressed since last call" queries or hooks.
            let buttons = u8::from(down(VK_LBUTTON))
                | (u8::from(down(VK_RBUTTON)) << 1)
                | (u8::from(down(VK_MBUTTON)) << 2);
            let pressed = buttons & !self.buttons;
            if pressed != 0 {
                let color = if pressed & 1 != 0 {
                    [45, 175, 255]
                } else if pressed & 2 != 0 {
                    [255, 150, 70]
                } else {
                    [110, 220, 100]
                };
                self.pulse = Some((position, color, std::time::Instant::now()));
            }
            self.buttons = buttons;
            if let Some((point, color, started)) = self.pulse {
                let opacity = if buttons != 0 {
                    1.0
                } else {
                    (1.0 - started.elapsed().as_secs_f32() / 0.3).max(0.0)
                };
                if opacity > 0.0 {
                    click = Some(ClickSample {
                        point,
                        color,
                        opacity,
                    });
                } else {
                    self.pulse = None;
                }
            }
        }
        (cursor.is_some() || click.is_some()).then_some(PointerSample { cursor, click })
    }
}

#[cfg(windows)]
fn physical_bounds(display: &screencraft_capture::monitors::Display, logical: Rect) -> Rect {
    let (x, y) = display.to_physical(logical.x, logical.y);
    Rect {
        x,
        y,
        width: logical.width * display.scale,
        height: logical.height * display.scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn physical_crop_mapping_handles_negative_origin_and_scaling() {
        // A 150%-scale display with negative desktop origin, cropped to 600x300
        // physical pixels and downscaled to a 300x150 recording.
        let bounds = Rect {
            x: -1800.0,
            y: 90.0,
            width: 600.0,
            height: 300.0,
        };
        assert_eq!(map_point(bounds, (-1800.0, 90.0), 300, 150), Some((0, 0)));
        assert_eq!(
            map_point(bounds, (-1500.0, 240.0), 300, 150),
            Some((150, 75))
        );
        assert_eq!(
            map_point(bounds, (-1201.0, 389.0), 300, 150),
            Some((299, 149))
        );
        assert_eq!(map_point(bounds, (-1801.0, 90.0), 300, 150), None);
        assert_eq!(map_point(bounds, (-1200.0, 90.0), 300, 150), None);
        assert_eq!(map_point(bounds, (-1500.0, 390.0), 300, 150), None);
    }

    #[cfg(windows)]
    #[test]
    fn logical_capture_bounds_use_the_selected_displays_dpi() {
        let monitor = screencraft_capture::monitors::Display {
            id: 2,
            handle: Default::default(),
            phys: (-1920, 0, 1920, 1080),
            scale: 1.5,
            is_primary: false,
        };
        let logical = Rect {
            x: -1200.0,
            y: 60.0,
            width: 400.0,
            height: 200.0,
        };
        let bounds = physical_bounds(&monitor, logical);
        assert_eq!(
            bounds,
            Rect {
                x: -1800.0,
                y: 90.0,
                width: 600.0,
                height: 300.0,
            }
        );
        assert_eq!(
            map_point(bounds, (-1500.0, 240.0), 300, 150),
            Some((150, 75))
        );
    }

    fn frame() -> Frame {
        Frame {
            width: 160,
            height: 100,
            bgra: [10, 20, 30, 255].repeat(160 * 100),
            pts_ns: 0,
        }
    }

    fn info() -> StartInfo {
        StartInfo {
            width: 160,
            height: 100,
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 160.0,
                height: 100.0,
            },
            display_id: Some(0),
            source_pixels: None,
            provides_system_audio: false,
        }
    }

    #[test]
    fn camera_overlay_is_circular_opaque_and_preserves_source() {
        let hub = CameraHub::new();
        let mut overlay = Overlay::new(&info(), false, false, Some(hub.clone()));
        let original = frame();
        assert!(overlay.apply(&original).is_none());
        hub.publish(CamFrame {
            width: 4,
            height: 2,
            rgb: [220, 70, 10].repeat(8),
            at: Instant::now(),
        });
        let result = overlay.apply(&original).unwrap();
        let bubble = Bubble::new(original.width, original.height).unwrap();
        let at = |x: i32, y: i32| {
            let index = (y as usize * original.width as usize + x as usize) * 4;
            &result[index..index + 4]
        };
        assert_eq!(
            at(
                bubble.left + bubble.diameter / 2,
                bubble.top + bubble.diameter / 2
            ),
            &[10, 70, 220, 255]
        );
        assert_eq!(at(bubble.left, bubble.top), &[10, 20, 30, 255]);
        assert_eq!(at(0, 0), &[10, 20, 30, 255]);
        let border = at(bubble.left + bubble.diameter / 2, bubble.top);
        assert_eq!(&border[..3], &[245, 245, 245]);
        assert_eq!(original.bgra, [10, 20, 30, 255].repeat(160 * 100));
        hub.clear();
        assert!(overlay.apply(&original).is_none());
    }

    #[test]
    fn cursor_and_click_pixels_clip_at_frame_edges() {
        let mut frame = frame();
        let mut canvas = Canvas {
            width: frame.width as i32,
            height: frame.height as i32,
            pixels: &mut frame.bgra,
        };
        PointerSample {
            cursor: Some((0, 0)),
            click: Some(ClickSample {
                point: (0, 0),
                color: [0, 200, 255],
                opacity: 1.0,
            }),
        }
        .draw(&mut canvas);
        assert_eq!(&frame.bgra[..4], &[20, 20, 20, 255]);
        assert_eq!(&frame.bgra[12 * 4..13 * 4], &[0, 200, 255, 255]);
        assert_eq!(&frame.bgra[159 * 4..160 * 4], &[10, 20, 30, 255]);
    }

    #[test]
    fn disabled_or_invalid_inputs_do_not_allocate_output() {
        let mut overlay = Overlay::new(&info(), false, false, None);
        let original = frame();
        assert!(overlay.apply(&original).is_none());
        let mut invalid = frame();
        invalid.bgra.truncate(1);
        assert!(overlay.apply(&invalid).is_none());
    }
}
