use super::*;

fn frame(
    ctx: &egui::Context,
    rec: &mut Recorder,
    prefs: &mut Prefs,
    size: Vec2,
    events: Vec<egui::Event>,
) -> Action {
    let mut result = Action::None;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| {
        result = rec.show(ui, prefs);
        if rec.phase == Phase::Recording {
            let mut used = Vec::new();
            for id in ["compact", "stop", "trash", "live", "take-shot"] {
                let r = ctx.read_response(ui.id().with(id)).unwrap().rect;
                assert!(ui.max_rect().contains_rect(r), "{id} {r:?}");
                assert!(used.iter().all(|other| !r.intersects(*other)), "{id}");
                used.push(r);
            }
        }
    });
    out.textures_delta.clear();
    result
}

#[test]
fn expand_and_collapse_during_manual_capture_keep_session_alive() {
    let ctx = egui::Context::default();
    let mut prefs = Prefs::default();
    let mut rec = Recorder::new(&ctx, &prefs);
    rec.phase = Phase::Recording;
    rec.started_at = Some(Instant::now());
    let start = rec.started_at;
    for width in [400., 530., 580., 1100.] {
        let size = Vec2::new(width, if width > 600. { 220. } else { 60. });
        let before = prefs.recorder_compact;
        let pos = Pos2::new(
            (width - 600.).max(0.) / 2. + 29.,
            size.y / 2. + if !before && size.y > 118. { 20. } else { 0. },
        );
        let _ = frame(&ctx, &mut rec, &mut prefs, size, vec![]);
        for pressed in [true, false] {
            let events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ];
            assert!(matches!(
                frame(&ctx, &mut rec, &mut prefs, size, events),
                Action::None
            ));
        }
        assert_ne!(before, prefs.recorder_compact);
        assert_eq!(rec.started_at, start);
        assert_eq!(rec.phase, Phase::Recording);
    }
}

#[test]
fn picker_never_resizes_window_or_clicks_through_to_record() {
    let ctx = egui::Context::default();
    let mut prefs = Prefs::default();
    let mut rec = Recorder::new(&ctx, &prefs);
    for size in [Vec2::new(400., 134.), Vec2::new(1000., 200.)] {
        rec.menu = Some(rec.menu_for_dev(MenuKind::Quality, &prefs));
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = rec.show(ui, &mut prefs);
            assert!(ctx.read_response(ui.id().with("rec")).is_none());
        });
        out.textures_delta.clear();
        assert!(!out.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .any(|c| matches!(
                c,
                egui::ViewportCommand::InnerSize(_) | egui::ViewportCommand::OuterPosition(_)
            )));
        assert!(rec.menu.is_some());
    }
}

#[test]
fn short_window_keeps_record_and_reaches_the_other_controls() {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut prefs = Prefs::default();
    let mut rec = Recorder::new(&ctx, &prefs);
    let size = Vec2::new(400., minimum_height(400.));
    let pos = Pos2::new(353., 44.);
    for more in [false, true] {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = rec.show(ui, &mut prefs);
            assert_eq!(
                ui.data(|d| d
                    .get_temp::<bool>(ui.id().with("more-options"))
                    .unwrap_or_default()),
                more
            );
            let id = if more {
                ui.id().with(("optr", "folder"))
            } else {
                ui.id().with("rec")
            };
            let control = ctx.read_response(id).unwrap().rect;
            assert!(ui.max_rect().contains_rect(control));
            for label in ["Cam off", "Mic off", "Sys off", "Sys on"] {
                assert!(kit::text_width(ui, label, 12.5) <= 46., "{label}");
            }
        });
        out.textures_delta.clear();
        for pressed in [true, false] {
            let events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ];
            assert!(matches!(
                frame(&ctx, &mut rec, &mut prefs, size, events),
                Action::None
            ));
        }
    }
}
