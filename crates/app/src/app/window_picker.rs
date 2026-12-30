//! The local picker and MCP share one background source probe and selection policy.
use super::*;
use crate::{icons, kit, theme::*};
use egui::{Align2, Color32, Rect, Sense, Vec2};
use screencraft_capture::WindowInfo;
use screencraft_control::{CaptureWindow, ControlWindow, WindowList};
use std::collections::HashMap;

type Key = (u32, Option<u32>);

fn key(w: &WindowInfo) -> Key {
    (w.id, w.process_id)
}

fn filtered<'a>(windows: &'a [WindowInfo], query: &str) -> impl Iterator<Item = &'a WindowInfo> {
    let q = query.trim().to_lowercase();
    windows.iter().filter(move |w| {
        q.is_empty()
            || w.title.to_lowercase().contains(&q)
            || w.app.to_lowercase().contains(&q)
            || (cfg!(windows)
                && q.ends_with(".exe")
                && w.app.to_lowercase() == q.trim_end_matches(".exe"))
            || w.process_id.is_some_and(|id| id.to_string().contains(&q))
    })
}

fn current(rec: &Recorder) -> Option<Key> {
    (rec.mode == Mode::Window).then_some((rec.window?, rec.window_pid))
}

fn list(rec: &Recorder, query: &str) -> WindowList {
    let windows = filtered(rec.windows(), query)
        .map(|w| ControlWindow {
            window_id: w.id,
            process_id: w.process_id,
            app: w.app.clone(),
            title: w.title.clone(),
            selected: current(rec) == Some(key(w)),
            minimized: w.minimized,
            active: w.active,
            x: (!w.minimized).then_some(w.x),
            y: (!w.minimized).then_some(w.y),
            width: w.width,
            height: w.height,
        })
        .collect();
    WindowList { windows }
}

fn lookup(windows: &[WindowInfo], target: CaptureWindow) -> Result<&WindowInfo, &'static str> {
    if target.application_audio_only && target.process_id.unwrap_or(0) == 0 {
        return Err("Use the process_id from list_windows for application audio.");
    }
    windows
        .iter()
        .find(|w| {
            w.id == target.window_id
                && target
                    .process_id
                    .is_none_or(|pid| w.process_id == Some(pid))
        })
        .ok_or("Window closed or changed. Refresh the window list and choose again.")
}

impl App {
    fn can_select_window(&self) -> bool {
        self.rec.phase == Phase::Idle
            && !self.streams.only
            && self.window_picker.is_none()
            && self.area_picker.is_none()
            && !self.shot_busy()
            && !self
                .preview_job
                .as_ref()
                .is_some_and(|job| !job.is_finished())
    }

    pub(super) fn queue_window_request(&mut self, request: Request, send: Responder) {
        if !cfg!(any(windows, target_os = "macos")) {
            let _ = send.send(Reply::Error(
                "Window selection is unavailable on this platform".into(),
            ));
        } else if matches!(request, Request::SetCaptureWindow(_)) && !self.can_select_window() {
            let _ = send.send(Reply::Error(
                "Wait until ScreenCraft is idle before choosing a window".into(),
            ));
        } else if self.pending_windows.len() >= 32 {
            let _ = send.send(Reply::Error(
                "Window list is busy. Retry in a moment.".into(),
            ));
        } else {
            self.pending_windows.push((request, send));
            self.rec.request_sources();
        }
    }

    pub(super) fn finish_window_requests(&mut self) {
        if self.rec.sources_busy || self.pending_windows.is_empty() {
            return;
        }
        for (request, send) in std::mem::take(&mut self.pending_windows) {
            if send.is_closed() {
                continue;
            }
            let reply = if !Prefs::mcp_allowed() || self.rec.mode.is_private() {
                Reply::Error("Access to local windows is disabled".into())
            } else if let Some(Err(e)) = &self.rec.sources {
                Reply::Error(format!("Cannot list windows: {e}"))
            } else {
                match request {
                    Request::ListWindows(p) => {
                        Reply::Windows(list(&self.rec, p.query.as_deref().unwrap_or("")))
                    }
                    Request::SetCaptureWindow(target) if self.can_select_window() => {
                        match lookup(self.rec.windows(), target).cloned() {
                            Ok(w) => match self.rec.select_agent_window(&w, &self.prefs, target.application_audio_only) {
                                Ok(()) => Reply::Setup(self.rec.capture_setup(&self.prefs)),
                                Err(e) => Reply::Error(e),
                            },
                            Err(e) => Reply::Error(e.into()),
                        }
                    }
                    _ => Reply::Error(
                        "Wait until ScreenCraft is idle before choosing a window".into(),
                    ),
                }
            };
            let _ = send.send(reply);
        }
    }

    pub(super) fn open_window_picker(&mut self) {
        if !self.can_select_window() {
            return;
        }
        #[cfg(windows)]
        {
            self.private.open = false;
        }
        self.window_picker = Some(Picker {
            selected: current(&self.rec),
            ..Default::default()
        });
        self.rec.request_sources();
    }

    pub(super) fn show_window_picker(&mut self, ctx: &egui::Context) {
        let Some(mut picker) = self.window_picker.take() else {
            return;
        };
        if self.rec.phase != Phase::Idle {
            return;
        }
        // Keep Recorder::refresh running even if the pointer is stationary.
        ctx.request_repaint_after(Duration::from_secs(1));
        // Use the recorder's work area at creation only. Moving/resizing the dialog is then native.
        #[cfg(windows)]
        if !picker.initialized {
            if let Some(work) = super::recorder_window::native_work(
                self.native_window,
                None,
                ctx.pixels_per_point(),
            ) {
                let outer = (work.size() - Vec2::splat(16.)).min(Vec2::new(640., 500.));
                picker.placement = Some((
                    work.center() - outer * 0.5,
                    (outer - Vec2::new(20., 50.)).max(Vec2::new(360., 300.)),
                ));
            }
        }
        let mut builder = ViewportBuilder::default()
            .with_title("ScreenCraft · Choose window")
            .with_inner_size([620., 450.])
            .with_min_inner_size([360., 300.])
            .with_resizable(true);
        if let Some((pos, size)) = picker.placement {
            builder = builder.with_position(pos).with_inner_size(size);
        }
        if self.prefs.recorder_always_on_top {
            builder = builder.with_always_on_top();
        }
        let result = ctx.show_viewport_immediate(
            ViewportId::from_hash_of("window-picker"),
            builder,
            |ui, _| {
                let frame = egui::Frame::new().fill(BG).inner_margin(14);
                egui::CentralPanel::default()
                    .frame(frame)
                    .show(ui, |ui| picker.ui(ui, &self.rec, &mut self.hover_window))
                    .inner
            },
        );
        match result {
            Outcome::Cancel => {}
            Outcome::Select(w) => {
                self.rec.select_window(&w);
                self.prefs.mode = self.rec.mode.name().into();
                self.prefs.save();
            }
            #[cfg(windows)]
            Outcome::Private => {
                let action = self
                    .rec
                    .apply(crate::recorder::MenuAction::PrivateDesktop, &mut self.prefs);
                self.handle_action(ctx, action);
            }
            Outcome::Stay | Outcome::Refresh => {
                if matches!(result, Outcome::Refresh) {
                    self.rec.request_sources();
                }
                self.window_picker = Some(picker);
                return;
            }
        }
        self.hover_window = None;
        ctx.request_repaint();
    }
}

#[derive(Default)]
pub(super) struct Picker {
    query: String,
    selected: Option<Key>,
    icons: HashMap<Key, egui::TextureHandle>,
    placement: Option<(Pos2, Vec2)>,
    initialized: bool,
}

enum Outcome {
    Stay,
    Cancel,
    Refresh,
    Select(WindowInfo),
    #[cfg(windows)]
    Private,
}

impl Picker {
    fn ui(&mut self, ui: &mut egui::Ui, rec: &Recorder, hover: &mut Option<WindowInfo>) -> Outcome {
        if ui.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
            return Outcome::Cancel;
        }
        let mut outcome = Outcome::Stay;
        ui.spacing_mut().item_spacing = Vec2::new(8., 8.);
        ui.spacing_mut().interact_size.y = 30.;
        ui.horizontal(|ui| {
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(ui.available_width() - 115.)
                    .hint_text("Search title, app or PID"),
            );
            if !self.initialized {
                search.request_focus();
                self.initialized = true;
            }
            if ui
                .add_enabled(
                    !rec.sources_busy,
                    egui::Button::new("Refresh").min_size(Vec2::new(90., 30.)),
                )
                .clicked()
            {
                outcome = Outcome::Refresh;
            }
        });
        let rows: Vec<_> = filtered(rec.windows(), &self.query).collect();
        let count = rows.len();
        let summary = match &rec.sources {
            Some(Err(e)) => format!("Could not list windows · {e}"),
            _ if rec.sources_busy => "Refreshing windows…".into(),
            _ if rec.windows().is_empty() => "No application windows found".into(),
            _ if rows.is_empty() => "No matching windows".into(),
            _ if rec.windows().len() == 1 => "1 window".into(),
            _ => format!("{count} of {} windows", rec.windows().len()),
        };
        ui.label(
            egui::RichText::new(kit::fit_text(ui, &summary, 13., ui.available_width()))
                .size(13.)
                .color(LABEL),
        );
        let height = (ui.available_height() - 82.).max(60.);
        let mut confirm = false;
        self.icons
            .retain(|k, _| rec.windows().iter().any(|w| key(w) == *k));
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 2.;
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(height)
                .show_rows(ui, 54., count, |ui, range| {
                    for &w in &rows[range] {
                        let response = self.row(ui, w);
                        if response.hovered() && !w.minimized {
                            *hover = Some(w.clone());
                        }
                        if response.clicked() || response.double_clicked() {
                            self.selected = Some(key(w));
                            confirm = response.double_clicked();
                        }
                    }
                });
        });
        let chosen = rows.iter().copied().find(|w| self.selected == Some(key(w)));
        let missing = self
            .selected
            .is_some_and(|k| !rec.windows().iter().any(|w| key(w) == k));
        let (hint, color) = if missing && !rec.sources_busy {
            ("Window no longer available. Choose again.", CLIP)
        } else if chosen.is_some_and(|w| w.minimized) {
            ("Restore the window before capture.", CLIP)
        } else if cfg!(windows) {
            ("Follows the window. Minimizing pauses video.", MUTED)
        } else {
            ("Choose a window to capture.", MUTED)
        };
        ui.label(egui::RichText::new(hint).size(12.).color(color));
        ui.horizontal(|ui| {
            #[cfg(windows)]
            if ui.button("Private desktop…").clicked() {
                outcome = Outcome::Private;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let button = egui::Button::new(egui::RichText::new("Select").color(Color32::WHITE))
                    .min_size(Vec2::new(80., 30.))
                    .fill(ACCENT);
                confirm |= ui.add_enabled(chosen.is_some(), button).clicked();
                if ui.button("Cancel").clicked() {
                    outcome = Outcome::Cancel;
                }
            });
        });
        if matches!(outcome, Outcome::Stay)
            && (confirm || ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            if let Some(window) = chosen {
                return Outcome::Select(window.clone());
            }
        }
        outcome
    }

    fn row(&mut self, ui: &mut egui::Ui, w: &WindowInfo) -> egui::Response {
        let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), 54.));
        let response = ui
            .interact(rect, ui.id().with(key(w)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let selected = self.selected == Some(key(w));
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        painter.rect_filled(
            rect,
            7.,
            if selected {
                mix(PANEL, ACCENT, 0.26)
            } else if response.hovered() {
                RAISE
            } else {
                PANEL
            },
        );
        if selected {
            painter.rect_stroke(
                rect,
                7.,
                egui::Stroke::new(1., ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        let icon =
            Rect::from_center_size(rect.left_center() + Vec2::new(24., 0.), Vec2::splat(24.));
        if let Some(bytes) = w.icon_rgba.as_ref().filter(|v| v.len() == 24 * 24 * 4) {
            let texture = self.icons.entry(key(w)).or_insert_with(|| {
                ui.ctx().load_texture(
                    format!("window-{}", w.id),
                    egui::ColorImage::from_rgba_unmultiplied([24, 24], bytes),
                    Default::default(),
                )
            });
            painter.image(
                texture.id(),
                icon,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
                Color32::WHITE,
            );
        } else {
            icons::paint(ui, "window", icon, ICON);
        }
        let (state, color) = if w.minimized {
            ("Minimized", CLIP)
        } else if w.active {
            ("Active", OK)
        } else if cfg!(windows) {
            ("Inactive", MUTED)
        } else {
            ("", MUTED)
        };
        let title = if w.title.is_empty() { &w.app } else { &w.title };
        let size = format!("{:.0} × {:.0} pt", w.width, w.height);
        let details = w
            .process_id
            .map_or_else(|| w.app.clone(), |pid| format!("{} · PID {pid}", w.app));
        let left = rect.left_center() + Vec2::new(46., 0.);
        let right = rect.right_center() - Vec2::new(12., 0.);
        let width = (rect.width() - 164.).max(1.);
        painter.text(
            left - Vec2::new(0., 10.),
            Align2::LEFT_CENTER,
            kit::fit_text(ui, title, 14., width),
            kit::font(14.),
            TEXT,
        );
        painter.text(
            left + Vec2::new(0., 10.),
            Align2::LEFT_CENTER,
            kit::fit_text(ui, &details, 12., width),
            kit::font(12.),
            MUTED,
        );
        painter.text(
            right - Vec2::new(0., 10.),
            Align2::RIGHT_CENTER,
            state,
            kit::font(12.),
            color,
        );
        painter.text(
            right + Vec2::new(0., 10.),
            Align2::RIGHT_CENTER,
            size,
            kit::font(12.),
            LABEL,
        );
        response.on_hover_text(format!("{title}\n{details}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screencraft_capture::Sources;

    fn sample(id: u32, minimized: bool) -> WindowInfo {
        WindowInfo {
            id,
            process_id: Some(100 + id),
            title: format!("Проект {id}"),
            app: "Editor".into(),
            x: -123.,
            y: 50.,
            width: 640.,
            height: 480.,
            active: false,
            minimized,
            icon_rgba: None,
        }
    }

    fn recorder(ctx: &egui::Context) -> Recorder {
        let mut rec = Recorder::new(ctx, &Prefs::default());
        rec.sources = Some(Ok(Sources {
            windows: vec![sample(3, false), sample(5, true)],
            ..Default::default()
        }));
        rec
    }

    #[test]
    fn window_filter_matches_title_app_and_pid_without_minimized_coordinates() {
        let mut rec = recorder(&egui::Context::default());
        rec.select_window(&sample(5, true));
        assert_eq!(list(&rec, "  EDitor ").windows.len(), 2);
        assert!(list(&rec, "missing").windows.is_empty());
        assert_eq!(list(&rec, "103").windows[0].x, Some(-123.));
        let result = list(&rec, "ПРОЕКТ 5");
        assert_eq!(result.windows.len(), 1);
        let w = &result.windows[0];
        assert!(w.minimized && w.selected && !w.active);
        assert_eq!((w.x, w.y, w.width, w.height), (None, None, 640., 480.));
    }

    #[test]
    fn window_selection_survives_reordering_but_rejects_recycled_handles() {
        let mut rec = recorder(&egui::Context::default());
        let target = CaptureWindow {
            window_id: 3,
            process_id: Some(103),
            application_audio_only: false,
        };
        assert!(lookup(rec.windows(), CaptureWindow { application_audio_only:true, process_id:None, ..target }).is_err());
        let w = lookup(rec.windows(), target).unwrap().clone();
        rec.select_window(&w);
        let windows = &mut rec.sources.as_mut().unwrap().as_mut().unwrap().windows;
        windows.reverse();
        windows[1].title = "Renamed".into();
        assert_eq!(rec.selected_window_title().as_deref(), Some("Renamed"));
        rec.sources.as_mut().unwrap().as_mut().unwrap().windows[1].process_id = Some(999);
        assert!(lookup(rec.windows(), target).is_err());
        assert!(rec.selected_window().is_none());
        assert!(!list(&rec, "").windows.iter().any(|w| w.selected));
        assert!(lookup(&[], target).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn agent_can_narrow_audio_without_unmuting_or_persisting_it() {
        use screencraft_engine::DeviceAudio;
        let mut rec = recorder(&egui::Context::default());
        let mut prefs = Prefs { system_audio: false, ..Default::default() };
        let w = sample(3, false);
        assert!(rec.select_agent_window(&w, &prefs, true).is_err());
        assert!(rec.window.is_none());
        assert_eq!(rec.device_audio(&prefs), Ok(DeviceAudio::Off));
        prefs.system_audio = true;
        let result = rec.select_agent_window(&w, &prefs, true);
        if screencraft_audio::process::check_support().is_err() {
            assert!(result.is_err() && rec.window.is_none());
            return;
        }
        result.unwrap();
        assert_eq!(rec.device_audio(&prefs), Ok(DeviceAudio::Application(103)));
        rec.select_agent_window(&sample(5, false), &prefs, false).unwrap();
        assert_eq!(rec.device_audio(&prefs), Ok(DeviceAudio::Application(105)));
        rec.mode = Mode::Area;
        assert_eq!(rec.device_audio(&prefs), Ok(DeviceAudio::Off));
        assert!(prefs.system_audio && !prefs.application_audio);
    }

    #[test]
    fn window_picker_accepts_typed_text_and_clicks_only_matching_rows() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        for (title, query, expected) in [
            ("Area Test Card", "card", Some(5)),
            ("Area Test Card", "сфкв", None),
            ("Проект 5", "ПРОЕКТ 5", Some(5)),
        ] {
            let mut rec = recorder(&ctx);
            rec.sources.as_mut().unwrap().as_mut().unwrap().windows[1].title = title.into();
            let mut picker = Picker::default();
            let mut frame = |events: Vec<egui::Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(620., 450.))),
                    events,
                    ..Default::default()
                };
                let mut selected = None;
                let mut out = ctx.run_ui(input, |ui| {
                    let panel = egui::Frame::new().inner_margin(14);
                    egui::CentralPanel::default().frame(panel).show(ui, |ui| {
                        if let Outcome::Select(w) = picker.ui(ui, &rec, &mut None) {
                            selected = Some(w.id);
                        }
                    });
                });
                out.textures_delta.clear();
                selected
            };
            frame(vec![]);
            frame(vec![egui::Event::Text(query.into())]);
            let mut click = |pos: Pos2| {
                frame(vec![egui::Event::PointerMoved(pos)]);
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                frame(vec![button(true)]);
                frame(vec![button(false)])
            };
            assert_eq!(click(Pos2::new(110., 102.)), None);
            assert_eq!(click(Pos2::new(562., 406.)), expected, "{query}");
            assert_eq!(picker.query, query);
        }
    }

    #[test]
    fn window_picker_adapts_and_never_confirms_a_filtered_out_row() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut rec = recorder(&ctx);
        let mut picker = Picker {
            selected: Some((5, Some(105))),
            ..Default::default()
        };
        for size in [
            Vec2::new(360., 300.),
            Vec2::new(620., 450.),
            Vec2::new(920., 680.),
        ] {
            for query in ["", "103", "none", "105"] {
                picker.query = query.into();
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    events: vec![egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Default::default(),
                    }],
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    let frame = egui::Frame::new().inner_margin(14);
                    egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                        let bounds = ui.max_rect();
                        let result = picker.ui(ui, &rec, &mut None);
                        assert_eq!(
                            matches!(result, Outcome::Select(w) if w.id == 5),
                            query.is_empty() || query == "105"
                        );
                        assert!(
                            bounds.expand(1.).contains_rect(ui.min_rect()),
                            "{bounds:?} {:?}",
                            ui.min_rect()
                        );
                    });
                });
                out.textures_delta.clear();
            }
            rec.sources
                .as_mut()
                .unwrap()
                .as_mut()
                .unwrap()
                .windows
                .reverse();
        }
    }
}
