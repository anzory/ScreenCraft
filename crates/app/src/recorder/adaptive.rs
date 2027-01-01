use super::*;

// Keep related controls together when the system window becomes narrower.
const INSET: f32 = 12.0;
const GROUP_GAP: f32 = 14.0;
const ROW_STEP: f32 = 53.0;
const CONTROL_TOP: f32 = 15.0;
const CONTROL_HEIGHT: f32 = 34.0;
const SOURCE_WIDTH: f32 = 300.0;
const INPUT_WIDTH: f32 = 282.0;
const OUTPUT_WIDTH: f32 = 322.0;
pub(super) const PREVIEW_WIDTH: f32 = if cfg!(windows) { 40.0 } else { 0.0 };
const RECORDING_WIDTH: f32 = 192.0 + PREVIEW_WIDTH;
const WINDOW_WIDTH: f32 = 376.0;
const GROUP_WIDTHS: [f32; 5] = [
    SOURCE_WIDTH,
    INPUT_WIDTH,
    OUTPUT_WIDTH,
    RECORDING_WIDTH,
    WINDOW_WIDTH,
];

fn group_rects(width: f32) -> [Rect; 5] {
    let right = width - INSET;
    let mut x = INSET;
    let mut y = INSET;
    GROUP_WIDTHS.map(|width| {
        if x > INSET && x + width > right {
            x = INSET;
            y += ROW_STEP;
        }
        let rect = Rect::from_min_size(
            Pos2::new(x, y),
            Vec2::new(width, CONTROL_TOP + CONTROL_HEIGHT),
        );
        x += width + GROUP_GAP;
        rect
    })
}

// A short native window has room for three rows. Keep the consent row on both pages.
const SHORT_HEIGHT: f32 = 2. * INSET + 2. * ROW_STEP + CONTROL_TOP + CONTROL_HEIGHT;

pub(crate) fn minimum_height(width: f32) -> f32 {
    idle_height(width).min(SHORT_HEIGHT)
}

pub(crate) fn idle_height(width: f32) -> f32 {
    group_rects(width)[4].bottom() + INSET
}

fn caption(ui: &egui::Ui, group: Rect, text: &str) {
    kit::spaced_text(ui, group.min + Vec2::new(1.0, 0.0), text, 9.5, MUTED, 1.14);
}

fn control_origin(group: Rect) -> Pos2 {
    group.min + Vec2::new(0.0, CONTROL_TOP)
}

impl Recorder {
    pub(super) fn draw_idle(&mut self, ui: &mut egui::Ui, bar: Rect, prefs: &mut Prefs) -> Action {
        let short = bar.height() + 0.5 < idle_height(bar.width());
        let page = ui.id().with("more-options");
        let more = short && ui.data(|d| d.get_temp::<bool>(page).unwrap_or_default());
        let [mut source, mut inputs, mut output, mut recording, mut window] =
            group_rects(bar.width()).map(|r| r.translate(bar.min.to_vec2()));
        if short {
            let at = |row: u8, width| {
                Rect::from_min_size(
                    bar.min + Vec2::new(INSET, INSET + f32::from(row) * ROW_STEP),
                    Vec2::new(width, CONTROL_TOP + CONTROL_HEIGHT),
                )
            };
            source = at(0, SOURCE_WIDTH);
            recording = at(1, RECORDING_WIDTH);
            inputs = at(0, INPUT_WIDTH);
            output = at(1, OUTPUT_WIDTH);
            window = at(2, WINDOW_WIDTH);
            let toggle = Rect::from_min_size(
                control_origin(source) + Vec2::new(SOURCE_WIDTH + 6., 0.),
                Vec2::new(70., CONTROL_HEIGHT),
            );
            if ui
                .place(
                    toggle,
                    egui::Button::new(if more { "Back" } else { "More" }),
                )
                .clicked()
            {
                ui.data_mut(|d| d.insert_temp(page, !more));
            }
        } else {
            ui.data_mut(|d| d.remove::<bool>(page));
        }
        let mut action = Action::None;
        if !more {
            caption(ui, source, "CAPTURE");
            caption(ui, recording, "RECORDING");
            action = self.draw_idle_source(ui, source, bar.left(), prefs);
            let recording_action = self.draw_idle_recording(ui, recording, prefs);
            if !matches!(recording_action, Action::None) {
                action = recording_action;
            }
        }
        if !short || more {
            caption(ui, inputs, "INPUTS");
            caption(ui, output, "OUTPUT");
            let input_action = self.draw_idle_inputs(ui, inputs, bar.left(), prefs);
            if !matches!(input_action, Action::None) {
                action = input_action;
            }
            self.draw_idle_output(ui, output, bar.left(), prefs);
        }
        caption(ui, window, "WINDOW & AGENT");
        let origin = control_origin(window);
        let consent = Rect::from_min_size(
            origin + Vec2::new(0.0, (CONTROL_HEIGHT - AGENT_CHECKBOX_H) / 2.0),
            Vec2::new(AGENT_CHECKBOX_W, AGENT_CHECKBOX_H),
        );
        if let Some(change) = agent_checkbox(ui, consent, self.agent_recording_allowed) {
            action = change;
        }
        let pin = Rect::from_min_size(
            Pos2::new(consent.right() + 6.0, consent.top()),
            Vec2::new(100.0, AGENT_CHECKBOX_H),
        );
        let pin_changed = ui
            .place(
                pin,
                egui::Checkbox::new(&mut prefs.recorder_always_on_top, "Stay on top"),
            )
            .on_hover_text("Keep the recorder window above other windows")
            .changed();
        let compact = Rect::from_min_max(
            Pos2::new(pin.right() + 6.0, consent.top()),
            Pos2::new(window.right(), consent.bottom()),
        );
        let compact_changed = ui
            .place(
                compact,
                egui::Checkbox::new(&mut prefs.recorder_compact, "Compact"),
            )
            .on_hover_text("Use the compact panel while recording")
            .changed();
        if pin_changed || compact_changed {
            prefs.save();
        }
        action
    }

    fn draw_idle_source(
        &mut self,
        ui: &mut egui::Ui,
        group: Rect,
        window_left: f32,
        prefs: &mut Prefs,
    ) -> Action {
        let modes = [
            (Mode::Display, "Display", "monitor"),
            (Mode::Window, "Window", "window"),
            (Mode::Area, "Area", "area"),
            (Mode::Camera, "Camera", "camera"),
        ];
        let segment = Rect::from_min_size(
            control_origin(group),
            Vec2::new(group.width(), CONTROL_HEIGHT),
        );
        let width = segment.width() / modes.len() as f32;
        ui.painter()
            .rect_filled(segment, CornerRadius::same(9), PANEL_2);
        let mut picked = None;
        for (index, (mode, label, icon)) in modes.into_iter().enumerate() {
            let rect = Rect::from_min_size(
                segment.min + Vec2::new(width * index as f32, 0.0),
                Vec2::new(width, CONTROL_HEIGHT),
            );
            let selected = self.mode == mode || (self.mode.is_private() && mode == Mode::Window);
            let response = ui.interact(rect, ui.id().with(("mode", index)), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
            });
            let round_left = if index == 0 { 9 } else { 0 };
            let round_right = if index == modes.len() - 1 { 9 } else { 0 };
            let corners = CornerRadius {
                nw: round_left,
                sw: round_left,
                ne: round_right,
                se: round_right,
            };
            if selected || response.hovered() {
                let fill = if selected { ACCENT } else { RAISE };
                ui.painter().rect_filled(rect.shrink(1.0), corners, fill);
            }
            if index != 0 {
                ui.painter().line_segment(
                    [
                        rect.left_top() + Vec2::new(0.0, 7.0),
                        rect.left_bottom() - Vec2::new(0.0, 7.0),
                    ],
                    Stroke::new(1.0, LINE_2),
                );
            }
            let color = if selected { Color32::WHITE } else { TEXT };
            icons::paint(
                ui,
                icon,
                Rect::from_center_size(
                    Pos2::new(rect.left() + 14.0, rect.center().y),
                    Vec2::splat(15.0),
                ),
                color,
            );
            ui.painter().with_clip_rect(rect).text(
                Pos2::new(rect.left() + 25.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                kit::font(12.5),
                color,
            );
            let response = if selected && self.mode == Mode::Window && mode == Mode::Window {
                if self.selected_window().is_some_and(|w| w.minimized) {
                    response.on_hover_text(format!("{} · Restore before capture", self.window_title))
                } else if let Some(warning) = self.mode.capture_warning(self.device_audio(prefs).unwrap_or(DeviceAudio::Off)) {
                    response.on_hover_text(format!("{}\n{warning}", self.window_title))
                } else {
                    response.on_hover_text(self.window_title.as_str())
                }
            } else {
                response
            };
            if response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                picked = Some((mode, rect.left() - window_left));
            }
        }
        ui.painter().rect_stroke(
            segment,
            CornerRadius::same(9),
            Stroke::new(1.0, LINE_2),
            StrokeKind::Inside,
        );
        picked.map_or(Action::None, |(mode, anchor)| {
            self.choose_mode(mode, anchor, prefs)
        })
    }

    fn draw_idle_inputs(
        &mut self,
        ui: &mut egui::Ui,
        group: Rect,
        window_left: f32,
        prefs: &mut Prefs,
    ) -> Action {
        let origin = control_origin(group);
        if self.mode.is_private() {
            #[cfg(windows)]
            {
                let label = if let Some(source) = &self.private_source {
                    let (width, height) = source.size();
                    format!("Private desktop  ·  {width} × {height}")
                } else {
                    "Connect private desktop…".to_string()
                };
                let (_, response) = opt_button_chev(ui, origin, "window", &label, group.width());
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    return Action::PrivateDesktop;
                }
            }
            return Action::None;
        }

        let camera = match (prefs.camera, prefs.camera_label.is_empty()) {
            (false, _) => "Cam off",
            (true, true) => "Camera",
            (true, false) => prefs.camera_label.as_str(),
        };
        let mic = match (prefs.microphone, prefs.microphone_name.is_empty()) {
            (false, _) => "Mic off",
            (true, true) => "Microphone",
            (true, false) => prefs.microphone_name.as_str(),
        };
        let app_audio = self.app_audio_selected(prefs);
        let system_enabled = self.device_audio(prefs) == Ok(DeviceAudio::System);
        let system = if app_audio {
            "App only"
        } else if system_enabled {
            "Sys on"
        } else {
            "Sys off"
        };
        let (mic_level, system_level) = self.live.levels();
        let options = [
            (
                "camera",
                camera,
                prefs.camera,
                MenuKind::Camera,
                crate::live::Input::Camera,
                0.0,
                self.live.camera_texture(),
            ),
            (
                "mic",
                mic,
                prefs.microphone,
                MenuKind::Mic,
                crate::live::Input::Mic,
                mic_level,
                None,
            ),
            (
                "audio",
                system,
                system_enabled || app_audio,
                MenuKind::Sys,
                crate::live::Input::Sys,
                system_level,
                None,
            ),
        ];
        let gap = 6.0;
        let columns = if self.mode == Mode::Camera { 2 } else { 3 };
        let width = (group.width() - gap * (columns - 1) as f32) / columns as f32;
        let mut clicked = None;
        for (index, (icon, label, enabled, menu, input, level, texture)) in
            options.into_iter().take(columns).enumerate()
        {
            let pos = origin + Vec2::new(index as f32 * (width + gap), 0.0);
            let loading = self.live.loading(input, prefs);
            let (_, response) = opt_button(
                ui, pos, icon, label, enabled, width, level, loading, texture,
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    !loading && ui.is_enabled(),
                    label,
                )
            });
            if response
                .on_hover_text(match menu {
                    MenuKind::Sys if app_audio => "Selected app and child processes, including other tabs",
                    MenuKind::Sys if enabled => "System audio on",
                    MenuKind::Sys => "System audio off",
                    MenuKind::Camera if !enabled => "Camera off",
                    MenuKind::Mic if !enabled => "Microphone off",
                    _ => label,
                })
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
                && !loading
            {
                clicked = Some((menu, pos.x - window_left));
            }
        }
        if let Some((menu, anchor)) = clicked {
            self.click_input(menu, anchor, prefs);
        }
        Action::None
    }

    fn draw_idle_output(
        &mut self,
        ui: &mut egui::Ui,
        group: Rect,
        window_left: f32,
        prefs: &mut Prefs,
    ) {
        let origin = control_origin(group);
        let resolution = RESOLUTIONS
            .iter()
            .find(|r| r.0 == prefs.max_long_side)
            .unwrap_or(&RESOLUTIONS[0]);
        let quality = format!("{} · {} fps", resolution.2, prefs.fps);
        let quality_limit = 146.0;
        // The helper adds 62 px for its icon, padding and chevron.
        let quality_label = kit::fit_text(ui, &quality, 12.5, quality_limit - 62.0);
        let (quality_rect, response) =
            opt_button_chev(ui, origin, "chart", &quality_label, quality_limit);
        if response
            .on_hover_text(format!("Resolution & frame rate · {quality}"))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            let items = self.quality_items(prefs);
            self.toggle_menu(MenuKind::Quality, items, origin.x - window_left);
        }
        let mut next = quality_rect.right() + 6.0;
        if matches!(self.mode, Mode::Area | Mode::Camera) {
            let tip = if self.mode == Mode::Camera {
                "Record vertically (9:16)"
            } else {
                "Keep the area 9:16 while you draw it"
            };
            let (vertical, response) =
                toggle_chip(ui, Pos2::new(next, origin.y), "9:16", prefs.vertical);
            if response
                .on_hover_text(tip)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                prefs.vertical = !prefs.vertical;
                prefs.save();
                if self.mode == Mode::Area {
                    self.area = None;
                }
            }
            next = vertical.right() + 6.0;
        }
        let (_, response) =
            opt_button_icon_right(ui, Pos2::new(next, origin.y), "Projects", "folder");
        if response
            .on_hover_text("Open projects")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            let items = self.folder_items(prefs);
            self.toggle_menu(MenuKind::Folder, items, next - window_left);
        }
    }

    fn draw_idle_recording(&mut self, ui: &mut egui::Ui, group: Rect, prefs: &Prefs) -> Action {
        let origin = control_origin(group);
        let center_y = origin.y + CONTROL_HEIGHT / 2.0;
        let loading = !self.mode.is_private() && self.live.any_loading(prefs);
        let mut action = Action::None;
        if live_button(ui, Pos2::new(origin.x + 27.0, center_y), self.streaming) {
            action = Action::Live;
        }
        if shot_button(ui, Pos2::new(origin.x + 77.0, center_y), CONTROL_HEIGHT) {
            action = Action::Screenshot;
        }

        #[cfg(windows)]
        {
            let rect = Rect::from_min_size(origin + Vec2::new(100., 0.), Vec2::splat(CONTROL_HEIGHT));
            let response = ui.interact(rect, ui.id().with("source-preview"), Sense::click());
            response.widget_info(|| egui::WidgetInfo::labeled(
                egui::WidgetType::Button, ui.is_enabled(), "Preview source",
            ));
            ui.painter().rect_filled(rect, 8., Color32::from_white_alpha(if response.hovered() { 36 } else { 14 }));
            icons::paint(ui, "eye", rect.shrink(7.), TEXT);
            if response.on_hover_text("Preview the selected source without recording")
                .on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
            {
                self.open_source_preview(prefs);
            }
        }
        let rect = Rect::from_min_max(Pos2::new(origin.x + 100.0 + PREVIEW_WIDTH, origin.y), group.right_bottom());
        let response = ui.interact(
            rect,
            ui.id().with("rec"),
            if loading {
                Sense::hover()
            } else {
                Sense::click()
            },
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                !loading && ui.is_enabled(),
                "Record",
            )
        });
        let fill = if loading {
            alpha(ACCENT, 0.5)
        } else if response.hovered() {
            ACCENT_2
        } else {
            ACCENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(9),
            Stroke::new(1.0, Color32::from_white_alpha(46)),
            StrokeKind::Inside,
        );
        ui.painter()
            .circle_filled(Pos2::new(rect.left() + 17.0, center_y), 7.0, Color32::WHITE);
        ui.painter().text(
            Pos2::new(rect.left() + 31.0, center_y),
            Align2::LEFT_CENTER,
            "Record",
            kit::font(13.5),
            Color32::WHITE,
        );
        if response
            .on_hover_cursor(if loading {
                egui::CursorIcon::NotAllowed
            } else {
                egui::CursorIcon::PointingHand
            })
            .clicked()
            && !loading
        {
            action = Action::Record;
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_idle_groups_wrap_without_intersections() {
        for width in (400..=1600).step_by(7) {
            let width = width as f32;
            let rects = group_rects(width);
            for (index, rect) in rects.iter().enumerate() {
                assert!(rect.left() >= INSET && rect.right() <= width - INSET);
                assert!(rect.top() >= INSET && rect.bottom() <= idle_height(width) - INSET);
                for other in &rects[..index] {
                    assert!(
                        !rect.intersects(*other),
                        "{width}: {rect:?} overlaps {other:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn adaptive_idle_uses_available_width() {
        let wide = group_rects(1600.0);
        let medium = group_rects(1000.0);
        let narrow = group_rects(400.0);
        assert_eq!(wide[0].top(), wide[4].top());
        assert_eq!(medium[4].top() - medium[0].top(), ROW_STEP);
        assert_eq!(narrow[4].top() - narrow[0].top(), ROW_STEP * 4.0);
        assert!(idle_height(400.0) <= 300.0);
    }
}
