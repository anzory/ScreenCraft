use crate::monitors;
use ::windows::Win32::Foundation::{HWND, POINT};
use ::windows::Win32::UI::WindowsAndMessaging::*;
use screencraft_core::project::Rect;

/// Pin the HWND to its owner before the capture backend starts. A closed
/// window's handle can be recycled while the encoder is still flushing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WindowTarget {
    id: u32,
    pid: u32,
    tid: u32,
}

impl WindowTarget {
    pub fn new(id: u32) -> Option<Self> {
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(HWND(id as usize as *mut _), Some(&mut pid)) };
        (id != 0 && pid != 0 && tid != 0).then_some(Self { id, pid, tid })
    }

    fn hwnd(self) -> HWND {
        HWND(self.id as usize as *mut _)
    }

    fn visible(self) -> bool {
        let hwnd = self.hwnd();
        unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && Self::new(self.id) == Some(self) }
    }

    pub(super) fn foreground(self) -> bool {
        unsafe { GetForegroundWindow() == self.hwnd() && self.visible() }
    }

    pub(super) fn owns(self, hwnd: HWND) -> bool {
        // GA_ROOT permits child controls but excludes separate owned popups.
        unsafe { hwnd != HWND::default() && GetAncestor(hwnd, GA_ROOT) == self.hwnd() }
    }

    /// Project a physical desktop point onto the fixed output in pixels.
    /// Exclude points occluded by other windows, including owned popups.
    pub fn project_cursor(self, output: (u32, u32), x: i32, y: i32) -> Option<(f64, f64)> {
        let bounds = Rect { x: 0.0, y: 0.0, width: output.0 as f64, height: output.1 as f64 };
        self.mapping(bounds, output)?.cursor(self, POINT { x, y })
    }

    pub(super) fn mapping(self, bounds: Rect, output: (u32, u32)) -> Option<Mapping> {
        if !self.visible() {
            return None;
        }
        Mapping::new(monitors::window_frame(self.hwnd())?, bounds, output)
    }
}

pub(super) struct Mapping {
    frame: (i32, i32, i32, i32),
    content: Rect,
}

impl Mapping {
    pub(super) fn cursor(&self, target: WindowTarget, point: POINT) -> Option<(f64, f64)> {
        let (x, y, _, _) = self.map(point.x as f64, point.y as f64, 0.0, 0.0)?;
        target.owns(unsafe { WindowFromPhysicalPoint(point) }).then_some((x, y))
    }

    fn new(frame: (i32, i32, i32, i32), bounds: Rect, output: (u32, u32)) -> Option<Self> {
        let (_, _, w, h) = frame;
        if w <= 0 || h <= 0 || output.0 == 0 || output.1 == 0 {
            return None;
        }
        // The input log is normalised against the initial logical bounds.
        // Use the same rounded pixel offsets as the WGC compositor.
        let (x, y, width, height) = crate::window_fit((w as u32, h as u32), output);
        let sx = bounds.width / output.0 as f64;
        let sy = bounds.height / output.1 as f64;
        let content = Rect {
            x: bounds.x + x as f64 * sx,
            y: bounds.y + y as f64 * sy,
            width: width as f64 * sx,
            height: height as f64 * sy,
        };
        Some(Self { frame, content })
    }

    pub(super) fn map(&self, x: f64, y: f64, w: f64, h: f64) -> Option<(f64, f64, f64, f64)> {
        let (left, top, width, height) = self.frame;
        let (x, y) = (x - left as f64, y - top as f64);
        let (width, height) = (width as f64, height as f64);
        if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
            return None;
        }
        let sx = self.content.width / width;
        let sy = self.content.height / height;
        Some((
            self.content.x + x * sx,
            self.content.y + y * sy,
            w.min(width - x) * sx,
            h.min(height - y) * sy,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect { x: -1200.0, y: 80.0, width: 800.0, height: 400.0 };

    #[test]
    fn moved_window_maps_to_initial_bounds_and_rejects_outside_points() {
        let m = Mapping::new((400, -300, 1600, 800), BOUNDS, (1000, 500)).unwrap();
        assert_eq!(m.map(1200.0, 100.0, 2.0, 30.0), Some((-800.0, 280.0, 1.0, 15.0)));
        assert_eq!(m.map(399.0, 100.0, 0.0, 0.0), None);
        assert_eq!(m.map(2000.0, 100.0, 0.0, 0.0), None);
        assert_eq!(m.map(400.0, 500.0, 0.0, 0.0), None);
        assert!(Mapping::new((0, 0, 0, 300), BOUNDS, (1000, 500)).is_none());
    }

    #[test]
    fn resized_window_maps_inside_bars_and_clips_caret() {
        let square = Mapping::new((-200, 300, 500, 500), BOUNDS, (1000, 500)).unwrap();
        assert_eq!(square.map(-200.0, 300.0, 5.0, 25.0), Some((-1000.0, 80.0, 4.0, 20.0)));
        let wide = Mapping::new((0, 0, 1600, 400), BOUNDS, (800, 400)).unwrap();
        assert_eq!(wide.map(0.0, 398.0, 4.0, 25.0), Some((-1200.0, 379.0, 2.0, 1.0)));
    }
}
