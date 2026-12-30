use super::*;
use screencraft_capture::private_desktop::Source;

#[derive(Default)]
pub(super) struct Panel {
    pub open: bool,
    code: String,
    last_check: Option<Instant>,
    message: Option<String>,
    preview: Option<egui::TextureHandle>,
    pub allowed: bool,
}

impl Panel {
    pub(super) fn check(&self, request: &Request) -> Result<(), &'static str> {
        match request {
            Request::ListWindows(_) | Request::SetCaptureWindow(_) => {
                Err("Leave Private desktop in ScreenCraft before accessing local windows")
            }
            Request::SetCaptureArea(_) => {
                Err("Select Display in ScreenCraft before changing a local area")
            }
            Request::Start
            | Request::PreviewCapture
            | Request::TakeScreenshot(_)
            | Request::StartStream(_)
            | Request::GetStreamPreview(_)
            | Request::AddMarker(_)
                if !self.allowed =>
            {
                Err("Authorize this private desktop in ScreenCraft first")
            }
            _ => Ok(()),
        }
    }

    fn connect(&mut self, ctx: &egui::Context, rec: &mut Recorder) -> Result<(), String> {
        let source = Source::connect(&self.code)?;
        self.preview(ctx, &source)?;
        rec.private_source = Some(source);
        self.code.clear();
        self.allowed = false;
        Ok(())
    }

    fn preview(&mut self, ctx: &egui::Context, source: &Source) -> Result<(), String> {
        let frame = source.still(Some(480))?;
        let mut pixels = frame.bgra;
        for p in pixels.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &pixels,
        );
        self.preview = Some(ctx.load_texture(
            "private-desktop-preview",
            image,
            egui::TextureOptions::LINEAR,
        ));
        Ok(())
    }

    fn ui(&mut self, ui: &mut egui::Ui, rec: &mut Recorder) -> bool {
        ui.spacing_mut().item_spacing.y = 10.;
        ui.heading("Private desktop");
        ui.label("Use a local source shared by an application on a separate Win32 desktop. No microphone, camera, system sound or local input.");
        ui.separator();
        let mut done = false;
        if let Some(source) = rec.private_source.as_ref() {
            let (w, h) = source.size();
            ui.strong(format!("{} × {} px   ·   Process {}", w, h, source.pid()));
            if let Some(tex) = &self.preview {
                let v = tex.size_vec2();
                let scale = (ui.available_width() / v.x).min(225. / v.y).min(1.);
                ui.image((tex.id(), v * scale));
            }
            let mut disconnect = false;
            ui.horizontal(|ui| {
                if ui.button("Refresh snapshot").clicked() {
                    self.preview = None;
                    self.message = self.preview(ui.ctx(), source).err();
                    if self.message.is_some() {
                        self.allowed = false;
                    }
                }
                disconnect = ui.button("Disconnect").clicked();
            });
            if disconnect {
                *self = Self {
                    open: true,
                    ..Default::default()
                };
                rec.private_source = None;
                return false;
            }
            ui.add_enabled_ui(
                rec.agent_recording_allowed && self.preview.is_some(),
                |ui| {
                    ui.checkbox(
                        &mut self.allowed,
                        "Allow MCP capture of this source until disconnected",
                    );
                },
            );
            if !rec.agent_recording_allowed {
                ui.weak("Enable Allow agent recording on the recorder bar to use MCP.");
            }
            done = ui
                .add_enabled(self.preview.is_some(), egui::Button::new("Done"))
                .clicked();
        } else {
            ui.label("Paste the session code from the publisher");
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.code)
                    .password(true)
                    .char_limit(64)
                    .desired_width(f32::INFINITY)
                    .hint_text("32 hexadecimal characters"),
            );
            if ui.button("Connect and preview").clicked()
                || field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                self.message = self.connect(ui.ctx(), rec).err();
            }
            ui.weak("Run screencraft-desktop.exe from the ScreenCraft folder to try the sample.");
        }
        if let Some(error) = &self.message {
            ui.colored_label(crate::theme::DANGER, error);
        }
        done
    }
}

impl App {
    pub(super) fn private_window(&mut self, ctx: &egui::Context) {
        if !self.rec.mode.is_private() {
            if self.private.preview.is_some() || self.private.allowed {
                self.preview_consent = Default::default();
                self.streams.revoke();
            }
            self.private = Panel::default();
            self.rec.private_source = None;
            return;
        }
        if self.rec.phase == Phase::Idle && self.rec.private_source.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
            if self
                .private
                .last_check
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
            {
                self.private.last_check = Some(Instant::now());
                let ready = self
                    .rec
                    .preview_request(&self.prefs)
                    .and_then(|req| screencraft_capture::screen_geometry(&req));
                if let Err(message) = ready {
                    self.rec.private_source = None;
                    self.preview_consent = Default::default();
                    self.streams.revoke();
                    self.private = Panel {
                        open: self.private.open,
                        message: Some(message.clone()),
                        ..Default::default()
                    };
                    if !self.private.open {
                        self.rec.show_error(message);
                    }
                }
            }
        }
        if !self.private.open {
            return;
        }
        if self.rec.phase != Phase::Idle {
            self.private.open = false;
            return;
        }
        let builder = ViewportBuilder::default()
            .with_title("ScreenCraft · Private desktop")
            .with_inner_size([520., 510.])
            .with_min_inner_size([360., 320.]);
        let mut close = false;
        let old_allowed = self.private.allowed;
        let had_source = self.rec.private_source.is_some();
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("private-desktop-settings"),
            builder,
            |ui, _| {
                let frame = egui::Frame::new().fill(crate::theme::BG).inner_margin(18);
                egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        close = self.private.ui(ui, &mut self.rec);
                    });
                });
                close |= ui.ctx().input(|i| i.viewport().close_requested());
            },
        );
        if old_allowed && !self.private.allowed || had_source != self.rec.private_source.is_some() {
            self.preview_consent = Default::default();
            self.streams.revoke();
        }
        if close {
            self.private.open = false;
            self.private.code.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stills::{save, Shot};
    use screencraft_control::ScreenshotParams;
    use screencraft_engine::Recording;
    use std::{
        fs,
        io::{BufRead, BufReader},
        path::PathBuf,
        process::{Command, Stdio},
        sync::{atomic::Ordering, Arc},
    };

    #[test]
    fn private_mcp_requires_consent_and_cannot_retarget_the_visible_display() {
        let mut panel = Panel::default();
        let area = Request::SetCaptureArea(screencraft_control::CaptureArea {
            display_id: 1,
            x: 0,
            y: 0,
            width: 200,
            height: 200,
        });
        for allowed in [false, true] {
            panel.allowed = allowed;
            assert!(panel.check(&area).is_err());
            assert!(panel.check(&Request::ListWindows(screencraft_control::ListWindowsParams { query: None })).is_err());
            assert!(panel.check(&Request::SetCaptureWindow(screencraft_control::CaptureWindow {
                window_id: 7, process_id: Some(11), application_audio_only: true,
            })).is_err());
            assert!(panel.check(&Request::Status).is_ok());
            assert!(panel
                .check(&Request::Stop {
                    recording_id: "stop".into()
                })
                .is_ok());
            for req in [
                Request::Start,
                Request::TakeScreenshot(Default::default()),
                Request::PreviewCapture,
                Request::StartStream(screencraft_control::StartStream {
                    profile: "Local".into(),
                    record_locally: false,
                }),
            ] {
                assert_eq!(panel.check(&req).is_ok(), allowed);
            }
        }
    }

    #[test]
    fn private_source_never_defaults_to_a_display() {
        let prefs = Prefs {
            mode: "private_desktop".into(),
            camera: true,
            microphone: true,
            system_audio: true,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let recorder = Recorder::new(&ctx, &prefs);
        assert!(recorder.mode.is_private());
        assert!(recorder.preview_request(&prefs).is_err());
        assert!(recorder.build_options(&prefs, false).is_err());
        let setup = recorder.capture_setup(&prefs);
        assert_eq!(setup.mode, "private_desktop");
        assert!(!setup.microphone && !setup.system_audio && !setup.camera);
        assert!(setup.source_error.is_some() && setup.display_id.is_none());
    }

    #[test]
    #[ignore = "build screencraft-desktop first, uses only the bundled cooperative demo"]
    fn two_windows_on_a_private_desktop() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let demo = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("screencraft-desktop.exe");
        let mut fixture = Command::new(demo)
            .current_dir(&base)
            .args(["--seconds", "6", "--fps", "30"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(fixture.stdout.take().unwrap()).lines();
        let code = lines
            .next()
            .expect("demo exited before publishing")
            .unwrap();
        let source = Source::connect(&code).unwrap();
        assert_eq!(source.size(), (800, 450));
        let ctx = egui::Context::default();
        let dir = base
            .join("target")
            .join(format!("private-evidence-{}", uuid::Uuid::new_v4()));
        let prefs = Prefs {
            mode: "private_desktop".into(),
            recordings_dir: dir.clone(),
            camera: true,
            microphone: true,
            system_audio: true,
            ..Default::default()
        };
        let mut rec = Recorder::new(&ctx, &prefs);
        let mut panel = Panel {
            code: code.clone(),
            ..Default::default()
        };
        panel.connect(&ctx, &mut rec).unwrap();
        assert!(panel.code.is_empty() && !panel.allowed && panel.preview.is_some());
        assert_eq!(source.still(Some(640)).unwrap().width, 640);
        let setup = rec.capture_setup(&prefs);
        assert_eq!(setup.mode, "private_desktop");
        assert!(setup.source_error.is_none() && setup.display_id.is_none());
        assert!(!setup.microphone && !setup.system_audio && !setup.camera);
        let req = rec.preview_request(&prefs).unwrap();
        let still = screencraft_capture::capture_still(&req).unwrap();
        let shot = save(
            &dir,
            ScreenshotParams {
                filename: Some("Desktop".into()),
                return_preview: true,
                ..Default::default()
            },
            Shot {
                frame: Arc::new(still),
                frame_ms: None,
            },
            None,
            || true,
        )
        .unwrap();
        assert!(shot.preview.is_some());
        let png = image::open(&shot.saved.path).unwrap().to_rgb8();
        assert_eq!(png.dimensions(), (800, 450));
        assert_eq!(png.get_pixel(4, 4).0, [21, 25, 35]);
        assert_eq!(png.get_pixel(50, 90).0, [32, 54, 84]);
        for x in [600, 730] {
            assert_eq!(png.get_pixel(x, 350).0, [22, 163, 148]);
        }
        let mut options = rec.build_options(&prefs, false).unwrap();
        assert!(!options.microphone && !options.device_audio.enabled() && options.camera.is_none());
        // Guard the engine even if a future caller passes stale input flags.
        options.microphone = true;
        options.device_audio = screencraft_engine::DeviceAudio::System;
        options.hardware = screencraft_encode::HwPreference::Software;
        let mut recording = Recording::start(options).unwrap();
        let first = recording.latest_frame().unwrap();
        let pixel =
            |frame: &screencraft_engine::LiveFrame| frame.frame.bgra[4 * (150 * 800 + 100) + 2];
        recording.add_marker("First".into()).unwrap();
        std::thread::sleep(Duration::from_millis(650));
        let second = recording.latest_frame().unwrap();
        assert_ne!(pixel(&first), pixel(&second));
        recording.add_marker("Second".into()).unwrap();
        let feed = recording.subscribe_live();
        let next = feed.frames.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(next.timestamp_ms >= second.timestamp_ms);
        assert!(feed.audio.is_empty());
        let status = fixture.wait().unwrap();
        let exit: serde_json::Value =
            serde_json::from_str(&lines.last().unwrap().unwrap()).unwrap();
        assert!(status.success(), "Demo failed: {exit}");
        assert_eq!(exit["pixel_checks_passed"], true);
        assert_eq!(exit["input_desktop_unchanged"], true);
        assert_eq!(exit["desktop_handle_closed"], true);
        eprintln!("Demo report {exit}");
        let deadline = Instant::now() + Duration::from_secs(4);
        while !recording.stats.source_finished.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "private recorder did not stop on source loss"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(source.still(None).is_err());
        assert!(screencraft_capture::capture_still(&req).is_err());
        let done = recording.stop().unwrap();
        assert!(done.frames > 30);
        assert!(!done.project.media.has_system_audio && !done.project.media.has_microphone);
        assert!(done.project.media.camera.is_none());
        assert!(done.package.load_project().unwrap().config.cursor.hide);
        let input: serde_json::Value =
            serde_json::from_slice(&fs::read(done.package.dir.join("input.json")).unwrap())
                .unwrap();
        for field in ["moves", "clicks", "keys", "carets"] {
            assert!(input[field].as_array().unwrap().is_empty());
        }
        assert!(!fs::read_to_string(done.package.project_path())
            .unwrap()
            .contains(&code));
        let exported =
            crate::marker_export::export(&done.package.dir, Default::default(), || true).unwrap();
        assert_eq!(exported.count, 2);
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(exported.manifest_path).unwrap()).unwrap();
        for item in manifest["screenshots"].as_array().unwrap() {
            let frame = image::open(exported.directory.join(item["path"].as_str().unwrap()))
                .unwrap()
                .to_rgb8();
            assert_eq!(frame.dimensions(), (800, 450));
            let fg = frame.get_pixel(600, 350).0;
            assert!(
                fg[1] > 130 && fg[0] < 50 && fg[2] > 100,
                "decoded foreground {fg:?}"
            );
        }
        // Exercise the real panel with the retained snapshot. Use a separate
        // renderer and no live camera, audio, display, clipboard or user prefs.
        if let Ok(mut view) = crate::headless::Headless::new([520, 510], 1.) {
            let rgba = image::DynamicImage::ImageRgb8(png).into_rgba8();
            let picture = egui::ColorImage::from_rgba_unmultiplied([800, 450], &rgba);
            panel.preview = Some(view.ctx.load_texture(
                "fixture",
                picture,
                egui::TextureOptions::LINEAR,
            ));
            rec.agent_recording_allowed = true;
            let pixels = view.frame(|ui| {
                let frame = egui::Frame::new().fill(crate::theme::BG).inner_margin(18);
                egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                    panel.ui(ui, &mut rec);
                });
            });
            image::save_buffer(
                dir.join("Panel.png"),
                &pixels,
                520,
                510,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
        eprintln!(
            "Verified {} frames, PNG and marker exports in {}",
            done.frames,
            dir.display()
        );
    }
}
