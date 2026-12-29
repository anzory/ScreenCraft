//! Placement belongs to the recorder window, independently of the selected capture source.
use crate::prefs::{Prefs, RecorderPlacement};
use crate::recorder::{minimum_height, Phase, Recorder};
use eframe::egui::{self, pos2, vec2, Pos2, Rect, Vec2, ViewportCommand as Cmd, WindowLevel};

const MIN: Vec2 = vec2(400., 134.);
const INITIAL: Vec2 = vec2(1100., 210.);

pub fn recorder_viewport() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title("ScreenCraft")
        .with_inner_size(INITIAL)
        .with_min_inner_size(MIN)
        .with_decorations(true)
        // eframe configures one shared wgpu painter from the ROOT viewport.
        // The recorder paints its own opaque background, but the full-screen
        // area picker and click-through outlines require an alpha backbuffer.
        .with_transparent(true)
        .with_resizable(true)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Normal,
    Compact(Vec2),
    Agent(Vec2),
    Parked,
}

impl Mode {
    fn level(self, pinned: bool) -> WindowLevel {
        if matches!(self, Self::Agent(_)) || (pinned && self != Self::Parked) {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        }
    }

    fn current(rec: &Recorder, prefs: &Prefs, available: f32) -> Self {
        if rec.agent_panel() {
            Self::Agent(rec.window_size(available, prefs.camera))
        } else if rec.phase == Phase::Idle && rec.parked {
            Self::Parked
        } else if rec.phase != Phase::Idle && prefs.recorder_compact {
            Self::Compact(rec.window_size(available, prefs.camera))
        } else {
            Self::Normal
        }
    }
}

#[derive(Default)]
pub(super) struct RecorderWindow {
    mode: Option<Mode>,
    level: Option<WindowLevel>,
    normal_frame: Vec2,
    maximized: bool,
    last_min: Option<Vec2>,
    last_work: Option<Rect>,
    last_scale: f32,
}

fn remember(outer: Rect, inner: Vec2, scale: f32) -> RecorderPlacement {
    RecorderPlacement {
        x: (outer.left() * scale).round() as i32,
        y: (outer.top() * scale).round() as i32,
        width: inner.x,
        height: inner.y,
    }
}

/// Work area and frame are in the same point coordinate space as egui's outer_rect.
fn restore(saved: Option<RecorderPlacement>, work: Rect, frame: Vec2, scale: f32) -> (Pos2, Vec2) {
    let saved = saved
        .filter(|p| p.width.is_finite() && p.height.is_finite() && p.width > 0. && p.height > 0.);
    let capacity = (work.size() - frame).max(Vec2::splat(1.));
    let mut size = saved
        .map_or(INITIAL, |p| vec2(p.width, p.height))
        .max(MIN)
        .min(capacity);
    size.y = size.y.max(minimum_height(size.x)).min(capacity.y);
    let extent = size + frame;
    let origin = saved
        .map(|p| pos2(p.x as f32, p.y as f32) / scale)
        .filter(|&p| work.intersects(Rect::from_min_size(p, extent)))
        .unwrap_or_else(|| work.center() - extent * 0.5);
    (origin.max(work.min).min(work.max - extent), size)
}

fn floating(work: Rect, size: Vec2, anchor: Option<Rect>) -> Pos2 {
    let bottom = anchor.map_or(pos2(work.center().x, work.bottom() - 24.), |r| {
        r.center_bottom()
    });
    (bottom - vec2(size.x * 0.5, size.y))
        .min(work.max - size)
        .max(work.min)
}

// Win32 handles negative origins, detached displays, taskbars and mixed DPI here.
// Never wait for the capture backend's asynchronous display enumeration.
#[cfg(windows)]
pub(super) fn native_work(hwnd: Option<isize>, saved: Option<RecorderPlacement>, scale: f32) -> Option<Rect> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let hwnd = hwnd?;
    // SAFETY: hwnd belongs to our root viewport. The output structure is sized for GetMonitorInfoW.
    unsafe {
        let monitor = match saved {
            // The invisible resize border of a snapped window can extend onto another monitor.
            Some(p) => MonitorFromRect(
                &RECT {
                    left: p.x,
                    top: p.y,
                    right: p.x.saturating_add((p.width * scale).max(1.) as i32),
                    bottom: p.y.saturating_add((p.height * scale).max(1.) as i32),
                },
                MONITOR_DEFAULTTONEAREST,
            ),
            None => MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST),
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let r = info.rcWork;
        Some(Rect::from_min_max(
            pos2(r.left as f32, r.top as f32) / scale,
            pos2(r.right as f32, r.bottom as f32) / scale,
        ))
    }
}

#[cfg(not(windows))]
fn native_work(_: Option<isize>, _: Option<RecorderPlacement>, _: f32) -> Option<Rect> {
    None
}

impl RecorderWindow {
    pub(super) fn update(
        &mut self,
        ctx: &egui::Context,
        hwnd: Option<isize>,
        rec: &Recorder,
        prefs: &mut Prefs,
    ) {
        let (outer, inner, monitor, maximized, minimized) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.outer_rect,
                v.inner_rect.map(|r| r.size()),
                v.monitor_size,
                v.maximized == Some(true),
                v.minimized == Some(true),
            )
        });
        if minimized {
            return;
        }
        let scale = ctx.pixels_per_point();
        let was_normal = self.mode == Some(Mode::Normal);
        let saved = prefs.recorder_window;
        let restoring = !was_normal
            && !rec.agent_panel()
            && if rec.phase == Phase::Idle {
                !rec.parked
            } else {
                !prefs.recorder_compact
            };
        let work = native_work(hwnd, if restoring { saved } else { None }, scale)
            .or_else(|| {
                let center = outer?.center();
                rec.displays()
                    .iter()
                    .map(|d| {
                        Rect::from_min_size(
                            pos2(d.x as f32, d.y as f32),
                            vec2(d.width as f32, d.height as f32),
                        )
                    })
                    .find(|r| r.contains(center))
            })
            .or_else(|| monitor.map(|size| Rect::from_min_size(Pos2::ZERO, size)));
        let mode = Mode::current(rec, prefs, work.map_or(504., |r| r.width()));
        let entering = self.mode != Some(mode);
        let level = mode.level(prefs.recorder_always_on_top || rec.streaming || rec.agent_stream);
        if self.level != Some(level) {
            ctx.send_viewport_cmd(Cmd::WindowLevel(level));
            self.level = Some(level);
        }
        let changed = self.last_work != work || self.last_scale != scale;
        if (was_normal || self.mode.is_none()) && !maximized {
            if let (Some(rect), Some(size)) = (outer, inner) {
                self.normal_frame = (rect.size() - size).max(Vec2::ZERO);
                if was_normal && size.x >= MIN.x - 1. && size.y >= MIN.y - 1. {
                    prefs.recorder_window = Some(remember(rect, size, scale));
                }
            }
        }
        if was_normal {
            self.maximized = maximized;
        }
        let normal = mode == Mode::Normal;
        if normal != was_normal || self.mode.is_none() || changed {
            if !normal && maximized {
                ctx.send_viewport_cmd(Cmd::Maximized(false));
            }
            if !normal {
                ctx.send_viewport_cmd(Cmd::MinInnerSize(Vec2::ZERO));
            }
            ctx.send_viewport_cmd(Cmd::Decorations(normal));
            ctx.send_viewport_cmd(Cmd::Resizable(normal));
            self.last_min = None;
        }
        match mode {
            Mode::Normal => {
                if let Some(work) = work {
                    let lost = outer.is_some_and(|r| {
                        !work.intersects(r)
                            || r.top() < work.top() - 40.
                            || r.top() > work.bottom() - 30.
                    });
                    let capacity = (work.size() - self.normal_frame).max(Vec2::splat(1.));
                    let width = if entering {
                        prefs
                            .recorder_window
                            .map_or(INITIAL.x, |p| p.width)
                            .max(MIN.x)
                    } else {
                        inner.unwrap_or(INITIAL).x
                    };
                    let min =
                        vec2(MIN.x, minimum_height(width.min(capacity.x)).max(MIN.y)).min(capacity);
                    if self.last_min != Some(min) {
                        ctx.send_viewport_cmd(Cmd::MinInnerSize(min));
                        self.last_min = Some(min);
                    }
                    let too_short = inner.is_some_and(|s| s.y + 1. < min.y);
                    if !maximized && (entering || changed || lost || too_short) {
                        let (origin, size) =
                            restore(prefs.recorder_window, work, self.normal_frame, scale);
                        ctx.send_viewport_cmd(Cmd::InnerSize(size));
                        ctx.send_viewport_cmd(Cmd::OuterPosition(origin));
                        if entering && self.maximized {
                            ctx.send_viewport_cmd(Cmd::Maximized(true));
                        }
                    }
                }
            }
            Mode::Parked if entering => {
                // Keep the root event loop alive while the editor owns the desktop.
                ctx.send_viewport_cmd(Cmd::InnerSize(Vec2::splat(1.)));
                ctx.send_viewport_cmd(Cmd::OuterPosition(pos2(-20000., -20000.)));
            }
            Mode::Parked => {}
            Mode::Compact(size) | Mode::Agent(size) => {
                let agent = matches!(mode, Mode::Agent(_));
                let anchor = if self.mode == Some(Mode::Parked) {
                    None
                } else {
                    outer
                };
                if entering || changed {
                    ctx.send_viewport_cmd(Cmd::InnerSize(size));
                }
                if let Some(work) = work {
                    let outside = outer.is_some_and(|r| !work.expand(2.).contains_rect(r));
                    if entering || changed || (agent && outside) {
                        ctx.send_viewport_cmd(Cmd::OuterPosition(floating(work, size, anchor)));
                    }
                }
            }
        }
        self.mode = Some(mode);
        self.last_work = work;
        self.last_scale = scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_recorder_keeps_alpha_for_child_overlays() {
        let root = recorder_viewport();
        assert_eq!(root.transparent, Some(true));
        assert_eq!(root.decorations, Some(true));
        assert_eq!(root.resizable, Some(true));
    }

    #[test]
    fn native_frame_and_work_area_survive_dpi_and_detached_displays() {
        let stale = RecorderPlacement {
            x: 156,
            y: 859,
            width: 1488.,
            height: 155.,
        };
        for scale in [1., 1.25, 1.5, 1.75, 2.] {
            for origin in [Pos2::ZERO, pos2(-1518., -200.), pos2(2200., 80.)] {
                let work = Rect::from_min_size(origin / scale, vec2(1518., 709.) / scale);
                let frame = vec2(16., 39.);
                for saved in [
                    None,
                    Some(stale),
                    Some(RecorderPlacement {
                        x: i32::MIN,
                        y: i32::MAX,
                        width: f32::MAX,
                        height: 0.1,
                    }),
                ] {
                    let (p, inner) = restore(saved, work, frame, scale);
                    let outer = Rect::from_min_size(p, inner + frame);
                    assert!(work.expand(0.01).contains_rect(outer));
                    assert!(inner.y >= minimum_height(inner.x));
                    for size in [vec2(504., 130.), vec2(530., 60.), vec2(240., 60.)] {
                        let top = floating(work, size, Some(outer));
                        assert!(work
                            .expand(0.01)
                            .contains_rect(Rect::from_min_size(top, size)));
                    }
                }
            }
        }
    }

    #[test]
    fn normal_placement_round_trips_and_legacy_settings_load() {
        let prefs: Prefs = serde_json::from_str(r#"{"fps":60}"#).unwrap();
        assert_eq!(prefs.fps, 60);
        assert!(
            prefs.recorder_compact
                && !prefs.recorder_always_on_top
                && prefs.recorder_window.is_none()
        );
        let client = vec2(880., 300.);
        let frame = vec2(16., 39.);
        let outer = Rect::from_min_size(pos2(-1250., 50.), client + frame);
        let work = Rect::from_min_size(pos2(-1500., 0.), vec2(1500., 900.));
        let p = remember(outer, client, 1.5);
        let json = serde_json::to_string(&Prefs {
            recorder_window: Some(p),
            ..prefs
        })
        .unwrap();
        let prefs: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(
            restore(prefs.recorder_window, work, frame, 1.5),
            (outer.min, client)
        );
    }

    #[test]
    fn compact_and_parked_do_not_replace_normal_window_and_agent_stays_visible() {
        let ctx = egui::Context::default();
        let mut prefs = Prefs::default();
        let mut rec = Recorder::new(&ctx, &prefs);
        let mut window = RecorderWindow::default();
        let normal = Rect::from_min_size(pos2(40., 50.), vec2(930., 310.));
        let compact = Rect::from_min_size(pos2(60., 110.), vec2(530., 60.));
        let mut step = |rec: &Recorder, prefs: &mut Prefs, rect: Rect| {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, rect.size())),
                ..Default::default()
            };
            let v = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            v.monitor_size = Some(vec2(1400., 850.));
            v.inner_rect = Some(rect);
            v.outer_rect = Some(rect);
            let mut out = ctx.run_ui(input, |_| window.update(&ctx, None, rec, prefs));
            out.textures_delta.clear();
            out.viewport_output
                .remove(&egui::ViewportId::ROOT)
                .unwrap()
                .commands
        };
        let _ = step(&rec, &mut prefs, normal);
        assert!(!step(&rec, &mut prefs, normal)
            .iter()
            .any(|cmd| matches!(cmd, Cmd::OuterPosition(_) | Cmd::InnerSize(_))));
        rec.phase = Phase::Recording;
        let commands = step(&rec, &mut prefs, normal);
        assert!(commands.contains(&Cmd::Decorations(false)));
        assert!(commands.contains(&Cmd::InnerSize(compact.size())));
        rec.parked = true;
        rec.phase = Phase::Idle;
        let _ = step(&rec, &mut prefs, compact);
        rec.started_by_mcp = true;
        rec.phase = Phase::Countdown;
        prefs.recorder_compact = false;
        let parked = Rect::from_min_size(pos2(-20000., -20000.), Vec2::splat(1.));
        let commands = step(&rec, &mut prefs, parked);
        assert!(commands.contains(&Cmd::WindowLevel(WindowLevel::AlwaysOnTop)));
        assert!(commands
            .iter()
            .any(|c| matches!(c, Cmd::OuterPosition(p) if p.y>0. && p.x>0.)));
        rec.phase = Phase::Idle;
        rec.parked = false;
        let commands = step(&rec, &mut prefs, compact);
        assert!(commands.contains(&Cmd::Decorations(true)));
        assert!(commands.contains(&Cmd::WindowLevel(WindowLevel::Normal)));
        assert!(commands.contains(&Cmd::InnerSize(normal.size())));
        assert!(commands.contains(&Cmd::OuterPosition(normal.min)));
        assert_eq!(
            prefs.recorder_window,
            Some(remember(normal, normal.size(), 1.))
        );
    }
}
