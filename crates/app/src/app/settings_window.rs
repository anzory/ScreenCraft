//! Windows settings placement. The client size excludes the native frame, but
//! the outer position and the monitor work area include it.
use super::recorder_window::{native_work, remember};
use super::tray::startup::Startup;
use crate::prefs::Prefs;
use eframe::egui::{vec2, Context, Pos2, Rect, Vec2, ViewportBuilder, ViewportCommand};

const IDEAL: Vec2 = vec2(480., 610.);
const MIN: Vec2 = vec2(320., 230.);

#[derive(Clone, Copy, Debug)]
struct Placement {
    origin: Pos2,
    size: Vec2,
    minimum: Vec2,
}

fn fit(work: Rect, frame: Vec2, requested: Vec2, origin: Option<Pos2>) -> Placement {
    let capacity = (work.size() - frame).max(Vec2::splat(1.));
    let minimum = MIN.min(capacity);
    // Drop the margin before making a small dialog smaller than its normal minimum.
    let inset = ((capacity - minimum) * 0.5).min(Vec2::splat(8.));
    let size = requested.max(minimum).min(capacity - inset * 2.);
    let outer = size + frame;
    let start = work.min + inset;
    let end = (work.max - inset - outer).max(start);
    let origin = origin
        .unwrap_or(work.center() - outer * 0.5)
        .max(start)
        .min(end);
    Placement {
        origin,
        size,
        minimum,
    }
}

#[derive(Default)]
pub(crate) struct SettingsWindow {
    pub(crate) startup: Startup,
    initial: Option<Placement>,
    last_work: Option<(Rect, f32)>,
}

impl SettingsWindow {
    pub(super) fn prepare(
        &mut self,
        ctx: &Context,
        hwnd: Option<isize>,
        parked: bool,
        prefs: &Prefs,
    ) {
        // Keep the creation parameters stable for the lifetime of this viewport.
        // Otherwise moving the recorder can undo a user's move or resize of Settings.
        if self.initial.is_none() {
            let scale = ctx.pixels_per_point();
            let frame = ctx.input(|i| {
                let v = i.viewport();
                Some(v.outer_rect?.size() - v.inner_rect?.size())
            });
            // A parked recorder is a tiny window outside the virtual screen.
            let saved = if parked { prefs.recorder_window } else { None };
            if let Some(work) = native_work(hwnd, saved, scale) {
                let estimate = frame.unwrap_or_default().max(vec2(16., 40.));
                self.initial = Some(fit(work, estimate, IDEAL, None));
            }
        }
    }

    pub(crate) fn builder(&self, prefs: &Prefs) -> ViewportBuilder {
        let mut builder = ViewportBuilder::default()
            .with_title("ScreenCraft · Settings")
            .with_resizable(true);
        builder = match self.initial {
            Some(p) => builder
                .with_position(p.origin)
                .with_inner_size(p.size)
                .with_min_inner_size(p.minimum),
            None => builder.with_inner_size(IDEAL).with_min_inner_size(MIN),
        };
        if prefs.recorder_always_on_top {
            builder.with_always_on_top()
        } else {
            builder
        }
    }

    pub(crate) fn fit_to_monitor(&mut self, ctx: &Context) {
        let Some((outer, inner)) = ctx.input(|i| {
            let v = i.viewport();
            if v.minimized == Some(true) || v.maximized == Some(true) {
                return None;
            }
            Some((v.outer_rect?, v.inner_rect?.size()))
        }) else {
            return;
        };
        // Query the dialog's own monitor after a move. Its scale and frame may
        // differ from the recorder's, especially when crossing mixed-DPI displays.
        let scale = ctx.pixels_per_point();
        let bounds = remember(outer, outer.size(), scale);
        let Some(work) = native_work(None, Some(bounds), scale) else {
            return;
        };
        if self.last_work == Some((work, scale)) {
            return;
        }
        let first = self.last_work.is_none();
        self.last_work = Some((work, scale));
        let frame = (outer.size() - inner).max(Vec2::ZERO);
        let p = fit(work, frame, inner, (!first).then_some(outer.min));
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(p.minimum));
        if (inner - p.size).abs().max_elem() * scale >= 1. {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(p.size));
        }
        if (outer.min - p.origin).abs().max_elem() * scale >= 1. {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(p.origin));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn settings_fit_above_the_taskbar_at_fractional_dpi() {
        // The guest that exposed the bug had 709 physical pixels above its taskbar.
        let work = Rect::from_min_max(Pos2::ZERO, pos2(1366., 709.)) / 1.25;
        let frame = vec2(20., 59.) / 1.25;
        let p = fit(work, frame, IDEAL, None);
        let bounds = Rect::from_min_size(p.origin, p.size + frame);
        assert!(work.contains_rect(bounds));
        assert!(bounds.bottom() <= work.bottom() - 7.99);
        assert!((work.center() - bounds.center()).length() < 0.01);
        assert_eq!(p.size.x, IDEAL.x);
        assert!(p.size.y < IDEAL.y);
    }

    #[test]
    fn settings_respect_taskbars_on_each_edge_and_negative_monitor_origins() {
        for scale in [1., 1.25, 1.5, 1.75, 2.] {
            for (min, max) in [
                ((-1306., -200.), (0., 568.)),
                ((-1366., -140.), (0., 568.)),
                ((-1366., -200.), (-60., 568.)),
                ((-1366., -200.), (0., 508.)),
                ((1920., 0.), (2360., 380.)),
            ] {
                let work = Rect::from_min_max(min.into(), max.into()) / scale;
                let frame = vec2(18., 49.);
                for origin in [None, Some(pos2(-2500., 1600.)), Some(pos2(3000., -900.))] {
                    let p = fit(work, frame, IDEAL, origin);
                    assert!(work
                        .expand(0.01)
                        .contains_rect(Rect::from_min_size(p.origin, p.size + frame)));
                    assert!(p.size.x >= p.minimum.x && p.size.y >= p.minimum.y);
                }
            }
        }
    }

    #[test]
    fn settings_keep_a_valid_manual_placement_on_a_work_area_change() {
        let work = Rect::from_min_size(pos2(120., 60.), vec2(1600., 880.));
        let origin = pos2(355., 115.);
        let size = vec2(720., 670.);
        let p = fit(work, vec2(22., 56.), size, Some(origin));
        assert_eq!(p.size, size);
        assert_eq!(p.origin, origin);
        assert_eq!(p.minimum, MIN);
    }
}
