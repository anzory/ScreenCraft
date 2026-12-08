use super::pixels;
use eframe::egui::{self, ViewportBuilder, ViewportId};
use screencraft_capture::DisplayInfo;
use screencraft_core::project::Rect;

const PRESETS: [(u32, u32); 3] = [(1280, 720), (1920, 1080), (1080, 1920)];
type Ratio = Option<(u32, u32)>;

pub(crate) struct SizeEditor {
    width: String,
    height: String,
    ratio: Ratio,
}

pub(crate) enum Edit {
    Pending,
    Cancel,
    Apply(Rect, Ratio),
}

impl SizeEditor {
    pub(crate) fn new(area: Rect, scale: f64, ratio: Ratio) -> Self {
        let (w, h) = pixels(area, scale);
        Self { width: w.to_string(), height: h.to_string(), ratio }
    }

    fn dimensions(&self, max: (u32, u32)) -> Option<(u32, u32)> {
        let w = self.width.parse().ok()?;
        let h = self.height.parse().ok()?;
        ((2..=max.0).contains(&w) && (2..=max.1).contains(&h)).then_some((w, h))
    }

    fn update_other(&mut self, width_changed: bool) {
        if let Some((rw, rh)) = self.ratio {
            let (source, target, factor) = if width_changed {
                (&self.width, &mut self.height, rh as f64 / rw as f64)
            } else {
                (&self.height, &mut self.width, rw as f64 / rh as f64)
            };
            if let Ok(value) = source.parse::<u32>() {
                *target = ((value as f64 * factor).round() as u32).to_string();
            }
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, area: Rect, display: &DisplayInfo) -> Edit {
        let max = ((display.width * display.scale).round() as u32, (display.height * display.scale).round() as u32);
        let mut outcome = Edit::Pending;
        let size = egui::vec2(352.0, 244.0);
        let builder = ViewportBuilder::default()
            .with_title("Capture area size")
            .with_inner_size(size)
            .with_resizable(false)
            .with_always_on_top()
            .with_position(egui::pos2(
                (display.x + display.width / 2.0) as f32 - size.x / 2.0,
                (display.y + display.height / 2.0) as f32 - size.y / 2.0,
            ));
        ctx.show_viewport_immediate(ViewportId::from_hash_of("capture-area-size"), builder, |ui, _| {
            egui::CentralPanel::default().show_inside(ui, |ui| {
                ui.label("Aspect ratio");
                ui.horizontal(|ui| {
                    for (label, ratio) in
                        [("Free", None), ("16:9", Some((16, 9))), ("9:16", Some((9, 16))), ("4:3", Some((4, 3))), ("1:1", Some((1, 1)))]
                    {
                        if ui.selectable_label(self.ratio == ratio, label).clicked() {
                            self.ratio = ratio;
                            self.update_other(true);
                            if ratio.is_some() && self.height.parse::<u32>().is_ok_and(|h| h > max.1) {
                                self.height = max.1.to_string();
                                self.update_other(false);
                            }
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let width_label = ui.label("Width");
                    if ui.add(egui::TextEdit::singleline(&mut self.width).desired_width(57.0)).labelled_by(width_label.id).changed() {
                        self.update_other(true);
                    }
                    let height_label = ui.label("Height");
                    if ui.add(egui::TextEdit::singleline(&mut self.height).desired_width(57.0)).labelled_by(height_label.id).changed() {
                        self.update_other(false);
                    }
                    ui.label("px");
                });
                ui.add_space(6.0);
                ui.label("Presets");
                ui.horizontal(|ui| {
                    for (w, h) in PRESETS {
                        if ui.add_enabled(w <= max.0 && h <= max.1, egui::Button::new(format!("{w} × {h}"))).clicked() {
                            self.width = w.to_string();
                            self.height = h.to_string();
                            self.ratio = Some(if w > h { (16, 9) } else { (9, 16) });
                        }
                    }
                });
                let dimensions = self.dimensions(max);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let apply = ui.add_enabled(dimensions.is_some(), egui::Button::new("Apply")).clicked();
                    if let Some((w, h)) = dimensions.filter(|_| apply || ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        outcome = Edit::Apply(resized(area, display, w, h), self.ratio);
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = Edit::Cancel;
                    }
                });
                if dimensions.is_none() {
                    ui.colored_label(crate::theme::DANGER, format!("Enter whole pixels from 2 × 2 to {} × {}.", max.0, max.1));
                }
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested()) {
                outcome = Edit::Cancel;
            }
        });
        outcome
    }
}

fn resized(area: Rect, display: &DisplayInfo, width: u32, height: u32) -> Rect {
    let scale = display.scale;
    let limit_x = (display.width * scale).round() - width as f64;
    let limit_y = (display.height * scale).round() - height as f64;
    let x = ((area.x - display.x) * scale).round().clamp(0.0, limit_x.max(0.0));
    let y = ((area.y - display.y) * scale).round().clamp(0.0, limit_y.max(0.0));
    Rect { x: display.x + x / scale, y: display.y + y / scale, width: width as f64 / scale, height: height as f64 / scale }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_pixel_size_at_fractional_scale_stays_on_selected_display() {
        let d = DisplayInfo { id: 2, name: String::new(), x: -1536.0, y: -32.0, width: 1536.0, height: 864.0, scale: 1.25, is_main: false };
        let r = resized(Rect { x: -20.0, y: 800.0, width: 8.0, height: 8.0 }, &d, 801, 601);
        assert_eq!(pixels(r, d.scale), (801, 601));
        assert_eq!((r.x + r.width, r.y + r.height), (0.0, 832.0));
        let mut edit = SizeEditor::new(r, d.scale, Some((4, 3)));
        edit.width = "800".into();
        edit.update_other(true);
        assert_eq!(edit.dimensions((1920, 1080)), Some((800, 600)));
        for invalid in ["", "-1", "3.5", "1921", "0"] {
            edit.width = invalid.into();
            assert!(edit.dimensions((1920, 1080)).is_none());
        }
    }
}
