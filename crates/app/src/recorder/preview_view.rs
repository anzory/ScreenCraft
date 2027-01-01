use crate::theme::{alpha, ACCENT_2, BG, DANGER, LINE, MUTED, OK, PANEL_2, RADIUS, TEXT};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};

struct Layout {
    matte: Rect,
    sidebar: Rect,
}

fn layout(full: Rect) -> Layout {
    let padding = (full.width().min(full.height()) * 0.1).clamp(0.0, 12.0);
    let inner = full.shrink(padding);
    let gap = (inner.width() * 0.05).clamp(0.0, 12.0);
    let sidebar_width = (inner.width() * 0.28)
        .clamp(126.0, 216.0)
        .min(inner.width() * 0.48);
    let sidebar_left = inner.right() - sidebar_width;
    Layout {
        matte: Rect::from_min_max(inner.min, Pos2::new(sidebar_left - gap, inner.bottom())),
        sidebar: Rect::from_min_max(Pos2::new(sidebar_left, inner.top()), inner.max),
    }
}

fn aspect_fit(bounds: Rect, size: Vec2) -> Option<Rect> {
    if !bounds.is_positive() || size.x <= 0.0 || size.y <= 0.0 {
        return None;
    }
    let scale = (bounds.width() / size.x).min(bounds.height() / size.y);
    Some(Rect::from_center_size(bounds.center(), size * scale))
}

pub(super) fn draw(
    ui: &mut egui::Ui,
    source: &str,
    texture: Option<&egui::TextureHandle>,
    message: Option<&str>,
    failed: bool,
) -> bool {
    let Layout { matte, sidebar } = layout(ui.max_rect());
    let radius = CornerRadius::same(RADIUS);
    let painter = ui.painter();
    painter.rect_filled(matte, radius, BG);
    painter.rect_stroke(matte, radius, Stroke::new(1.0, LINE), StrokeKind::Inside);
    painter.rect_filled(sidebar, radius, PANEL_2);
    painter.rect_stroke(sidebar, radius, Stroke::new(1.0, LINE), StrokeKind::Inside);

    match (message, texture) {
        (None, Some(texture)) => {
            if let Some(image) = aspect_fit(matte.shrink(2.0), texture.size_vec2()) {
                ui.painter().image(
                    texture.id(),
                    image,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        }
        (message, _) => {
            let message = message.unwrap_or("Waiting for preview…");
            let inset = (matte.width().min(matte.height()) * 0.15).clamp(0.0, 14.0);
            let body = matte.shrink(inset);
            if body.is_positive() {
                let color = if failed { TEXT } else { MUTED };
                let painter = ui.painter().with_clip_rect(body);
                let mut job = egui::text::LayoutJob::simple(
                    message.to_owned(),
                    FontId::proportional(14.0),
                    color,
                    body.width(),
                );
                job.wrap.max_rows = ((body.height() / 18.0).floor() as usize).max(1);
                let galley = painter.layout_job(job);
                let top = body.center().y - galley.size().y.min(body.height()) * 0.5;
                let left = body.center().x - galley.size().x.min(body.width()) * 0.5;
                painter.galley(Pos2::new(left, top), galley, color);
                ui.interact(matte, ui.id().with("preview_message"), Sense::hover())
                    .on_hover_text(message);
            }
        }
    }

    let inset = (sidebar.width().min(sidebar.height()) * 0.1).clamp(0.0, 12.0);
    let info = sidebar.shrink(inset);
    if info.height() < 22.0 || info.width() < 50.0 {
        return false;
    }
    let back = Rect::from_min_size(
        Pos2::new(info.left(), info.bottom() - 28.0_f32.min(info.height())),
        Vec2::new(info.width().min(88.0), 28.0_f32.min(info.height())),
    );
    if back.top() - info.top() >= 26.0 {
        let (status, color) = if failed {
            ("Unavailable", DANGER)
        } else if message.is_none() && texture.is_some() {
            ("Live preview", OK)
        } else {
            ("Preview", ACCENT_2)
        };
        let status_rect = Rect::from_min_size(info.min, Vec2::new(info.width(), 20.0));
        let painter = ui.painter().with_clip_rect(status_rect);
        let dot = Pos2::new(info.left() + 4.0, status_rect.center().y);
        painter.circle_filled(dot, 4.0, alpha(color, 0.2));
        painter.circle_filled(dot, 2.5, color);
        painter.text(
            Pos2::new(info.left() + 14.0, status_rect.center().y),
            egui::Align2::LEFT_CENTER,
            status,
            FontId::proportional(13.0),
            color,
        );

        if back.top() - status_rect.bottom() >= 24.0 {
            let source_rect = Rect::from_min_max(
                Pos2::new(info.left(), status_rect.bottom() + 5.0),
                Pos2::new(info.right(), back.top() - 5.0),
            );
            let painter = ui.painter().with_clip_rect(source_rect);
            let mut job = egui::text::LayoutJob::simple(
                source.to_owned(),
                FontId::proportional(13.0),
                TEXT,
                source_rect.width(),
            );
            job.wrap.max_rows = 1;
            let galley = painter.layout_job(job);
            painter.galley(source_rect.min, galley, TEXT);
            ui.interact(source_rect, ui.id().with("preview_source"), Sense::hover())
                .on_hover_text(source);
        }
    }
    ui.place(back, egui::Button::new("‹  Back"))
        .on_hover_text("Back (Esc)")
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_columns_stay_inside_and_separate_at_supported_sizes() {
        for size in [
            [400.0, 134.0],
            [1100.0, 210.0],
            [1920.0, 1080.0],
            [150.0, 55.0],
        ] {
            let full = Rect::from_min_size(Pos2::new(7.0, 8.0), Vec2::new(size[0], size[1]));
            let Layout { matte, sidebar } = layout(full);
            assert!(full.contains_rect(matte) && matte.is_positive());
            assert!(full.contains_rect(sidebar) && sidebar.is_positive());
            assert!(matte.right() < sidebar.left());
        }
    }

    #[test]
    fn aspect_fit_centers_wide_and_portrait_images() {
        let bounds = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(400.0, 300.0));
        for (size, expected) in [
            (Vec2::new(800.0, 400.0), Vec2::new(400.0, 200.0)),
            (Vec2::new(400.0, 800.0), Vec2::new(150.0, 300.0)),
        ] {
            let image = aspect_fit(bounds, size).unwrap();
            assert_eq!(image.center(), bounds.center());
            assert_eq!(image.size(), expected);
            assert!(bounds.contains_rect(image));
        }
        assert!(aspect_fit(bounds, Vec2::ZERO).is_none());
    }
}
