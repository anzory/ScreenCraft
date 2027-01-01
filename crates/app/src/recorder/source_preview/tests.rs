use super::*;
use crate::recorder::Action;
use screencraft_capture::StartInfo;
use std::sync::mpsc::{channel, Sender, SyncSender};

struct Fake {
    ready: Sender<(CaptureRequest, SyncSender<Event>)>,
    stopped: Sender<()>,
}
impl Capturer for Fake {
    fn start(
        &mut self,
        req: &CaptureRequest,
        _: Clock,
        tx: SyncSender<Event>,
    ) -> Result<StartInfo, String> {
        self.ready.send((req.clone(), tx)).unwrap();
        Ok(StartInfo {
            width: 1,
            height: 1,
            bounds: Default::default(),
            display_id: None,
            source_pixels: None,
            provides_system_audio: false,
        })
    }

    fn stop(&mut self) {
        let _ = self.stopped.send(());
    }
}

fn request() -> CaptureRequest {
    CaptureRequest {
        target: Target::Display(Some(12)),
        fps: 60,
        max_long_side: None,
        system_audio: true,
    }
}

fn pixel(r: u8) -> Frame {
    Frame {
        width: 1,
        height: 1,
        pts_ns: 0,
        bgra: vec![70, 50, r, 0],
    }
}

#[test]
fn rejects_empty_oversize_and_incomplete_pixels() {
    for w in [0, EDGE + 1, 2, u32::MAX] {
        assert!(to_image(Frame {
            width: w,
            ..pixel(12)
        })
        .is_err());
    }
}

#[test]
fn bounds_video_only_and_releases_idle_backend_on_close() {
    let (ready, opened) = channel();
    let (stopped, done) = channel();
    let slot = Arc::new(Mutex::new(None));
    spawn(
        Box::new(Fake { ready, stopped }),
        request(),
        None,
        Default::default(),
        &slot,
    )
    .unwrap();
    let (req, send) = opened.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(req.target, Target::Display(Some(12))));
    assert_eq!(req.fps, FPS);
    assert_eq!(req.max_long_side, Some(EDGE));
    assert!(!req.system_audio);
    for r in [1, 2, 3] {
        send.send(Event::Frame(pixel(r))).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(Ok(image)) = slot.lock().unwrap().as_ref() {
            if image.pixels == [Color32::from_rgb(3, 50, 70)] {
                break;
            }
        }
        assert!(Instant::now() < deadline, "last frame was lost");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(slot);
    done.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(send.send(Event::Frame(pixel(4))).is_err());
}

#[test]
fn source_loss_discards_pending_pixels() {
    let (ready, opened) = channel();
    let (stopped, done) = channel();
    let slot = Arc::new(Mutex::new(None));
    spawn(
        Box::new(Fake { ready, stopped }),
        request(),
        None,
        Default::default(),
        &slot,
    )
    .unwrap();
    let (_, send) = opened.recv_timeout(Duration::from_secs(2)).unwrap();
    send.send(Event::Frame(pixel(42))).unwrap();
    drop(send);
    done.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(&*slot.lock().unwrap(), Some(Err(_))));
}

#[test]
#[ignore = "requires two non-activating test windows and WGC permission"]
fn wgc_preview_follows_occluded_window_and_drops_minimized_pixels() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let (child, ids, _output) = crate::recording_sessions::wgc_recording::fixture(false);
    let pid = child.0.id();
    let id = ids[0];
    let hwnd = id as usize as *mut _;
    let slot = Arc::new(Mutex::new(None));
    let req = CaptureRequest {
        target: Target::Window(id),
        ..request()
    };
    spawn(create_capturer(), req, Some(pid), Default::default(), &slot).unwrap();
    let wait = |bars: Option<bool>| {
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            assert!(!ids.contains(&(unsafe { GetForegroundWindow() } as usize as u32)));
            if let Some(result) = slot.lock().unwrap().take() {
                match result {
                    Ok(image) => {
                        assert_eq!(image.size, [192, 108]);
                        let center = image.pixels[54 * 192 + 96];
                        assert!(center.g() > 150 && center.r() < 100);
                        if bars == Some(image.pixels[54 * 192 + 12].g() < 40) {
                            return;
                        }
                    }
                    Err(message) if bars.is_none() && message.contains("minimized") => return,
                    Err(message) => panic!("{message}"),
                }
            }
            assert!(Instant::now() < until, "preview timed out: {bars:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait(Some(false));
    for (w, h) in [(152, 190), (192, 108)] {
        monitors::validate_window(id, Some(pid)).unwrap();
        unsafe {
            assert_ne!(
                SetWindowPos(hwnd, HWND_BOTTOM, 290, 130, w, h, SWP_NOACTIVATE),
                0
            );
            assert_eq!(GetWindow(hwnd, GW_HWNDPREV) as usize as u32, ids[1]);
        }
        wait(Some(w == 152));
    }
    monitors::validate_window(id, Some(pid)).unwrap();
    unsafe {
        ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
    }
    wait(None);
    println!(
        "Preview followed the covered green window, fitted both sizes and cleared on minimize"
    );
}

#[test]
fn unverified_window_never_opens_a_backend() {
    let (ready, opened) = channel();
    let (stopped, done) = channel();
    let slot = Arc::new(Mutex::new(None));
    let req = CaptureRequest {
        target: Target::Window(1),
        ..request()
    };
    spawn(
        Box::new(Fake { ready, stopped }),
        req,
        None,
        Default::default(),
        &slot,
    )
    .unwrap();
    done.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(opened.try_recv().is_err());
    assert!(matches!(&*slot.lock().unwrap(), Some(Err(_))));
}

#[test]
fn live_texture_is_reused_and_cleared_on_failure_or_recording() {
    let ctx = egui::Context::default();
    let mut prefs = Prefs::default();
    let mut rec = Recorder::new(&ctx, &prefs);
    let latest = Arc::new(Mutex::new(None));
    rec.source_preview = Some(Preview {
        title: "Synthetic display".into(),
        mode: rec.mode,
        latest: latest.clone(),
        texture: None,
        error: None,
    });
    let mut draw = |rec: &mut Recorder| {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(matches!(rec.show(ui, &mut prefs), Action::None));
        });
        output.textures_delta.clear();
        rec.source_preview
            .as_ref()
            .and_then(|p| p.texture.as_ref().map(TextureHandle::id))
    };
    *latest.lock().unwrap() = Some(to_image(pixel(40)));
    let id = draw(&mut rec).unwrap();
    *latest.lock().unwrap() = Some(to_image(pixel(90)));
    assert_eq!(draw(&mut rec), Some(id));
    *latest.lock().unwrap() = Some(Err("source unavailable".into()));
    assert_eq!(draw(&mut rec), None);
    assert!(rec.preview_open());
    rec.phase = Phase::Starting;
    assert_eq!(draw(&mut rec), None);
    assert!(!rec.preview_open());
}

#[test]
fn back_and_minimize_drop_the_preview_and_keep_selected_area() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut prefs = Prefs::default();
    let mut rec = Recorder::new(&ctx, &prefs);
    rec.mode = Mode::Area;
    let area = Some(screencraft_core::project::Rect {
        x: 40.,
        y: 45.,
        width: 320.,
        height: 180.,
    });
    rec.area = area;
    let mut show = |rec: &mut Recorder, minimized: bool, events| {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400., 134.),
            )),
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .minimized = Some(minimized);
        let mut out = ctx.run_ui(input, |ui| {
            assert!(matches!(rec.show(ui, &mut prefs), Action::None));
        });
        out.textures_delta.clear();
        out.platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .into_iter()
            .find_map(|(_, n)| {
                if n.role() != egui::accesskit::Role::Button || !n.label()?.contains("Back") {
                    return None;
                }
                let r = n.bounds()?;
                Some(egui::pos2(
                    (r.x0 + r.x1) as f32 * 0.5,
                    (r.y0 + r.y1) as f32 * 0.5,
                ))
            })
    };
    for minimized in [false, true] {
        let slot = Arc::new(Mutex::new(Some(to_image(pixel(40)))));
        let worker = Arc::downgrade(&slot);
        rec.source_preview = Some(Preview {
            title: "Selected area".into(),
            mode: Mode::Area,
            latest: slot,
            texture: None,
            error: None,
        });
        let pos = show(&mut rec, false, vec![]).unwrap();
        if minimized {
            show(&mut rec, true, vec![]);
        } else {
            for pressed in [true, false] {
                show(
                    &mut rec,
                    false,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            pressed,
                            button: egui::PointerButton::Primary,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
        }
        assert!(worker.upgrade().is_none());
        assert!(!rec.preview_open());
        assert_eq!(rec.area, area);
    }
}

#[test]
fn button_does_not_record_and_escape_keeps_the_area_mode() {
    for (w, h) in [(400., 134.), (400., 180.), (1100., 210.), (1600., 220.)] {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        crate::theme::install(&ctx);
        let mut prefs = Prefs::default();
        let mut rec = Recorder::new(&ctx, &prefs);
        rec.mode = Mode::Area;
        rec.area = None; // force an error before any call to the platform
        let mut frame = |rec: &mut Recorder, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                events,
                ..Default::default()
            };
            let idle = !rec.preview_open();
            let mut out = ctx.run_ui(input, |ui| {
                assert!(matches!(rec.show(ui, &mut prefs), Action::None));
            });
            out.textures_delta.clear();
            use egui::ViewportCommand as Cmd;
            assert!(!out.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(|c| matches!(
                    c,
                    Cmd::Focus | Cmd::InnerSize(_) | Cmd::OuterPosition(_) | Cmd::Visible(_)
                )));
            // A scrollable panel has a different child Ui id. Locate the
            // actual button by its accessible name at all sizes.
            if !idle {
                return None;
            }
            let tree = out.platform_output.accesskit_update.unwrap();
            let bounds = |label: &str| {
                let (_, node) = tree
                    .nodes
                    .iter()
                    .find(|(_, n)| n.label() == Some(label))
                    .unwrap();
                let r = node.bounds().unwrap();
                egui::Rect::from_min_max(
                    egui::pos2(r.x0 as f32, r.y0 as f32),
                    egui::pos2(r.x1 as f32, r.y1 as f32),
                )
            };
            let button = bounds("Preview source");
            for other in ["Record", "Screenshot", "Live settings"] {
                assert!(!button.intersects(bounds(other)));
            }
            assert!(button.right() <= w && button.bottom() <= h);
            Some(button.center())
        };
        let pos = frame(&mut rec, vec![]).unwrap();
        for pressed in [true, false] {
            frame(
                &mut rec,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        assert!(rec.preview_open());
        assert!(rec.source_preview.as_ref().unwrap().error.is_some());
        assert!(frame(&mut rec, vec![]).is_none());
        frame(
            &mut rec,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert!(!rec.preview_open());
        assert_eq!(rec.mode, Mode::Area);
        assert_eq!(rec.phase, Phase::Idle);
    }
}
